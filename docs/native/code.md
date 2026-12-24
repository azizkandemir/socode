# Code: run, code insight and debug

Status: in progress on branch `AK/ide-features` (started 2026-11-18). This file is the
contract the parts are built against; each part's section is filled in by whoever builds it.

## 1. Goal

SOCode is an agent development environment, not an IDE. This adds the three things that
most often send its user to an IDE, and no more:

1. **Run**: run configurations per project, "run this file / this test", output in the dock.
2. **Code insight**: syntax and type errors, go to definition, find usages, hover,
   completion and signature help, from language servers.
3. **Debug**: breakpoints, stepping, the stack, variables and a console, over the Debug
   Adapter Protocol.

Each is one headless service in `socode-core` with two faces: the panes, and MCP tools so
an agent can run, inspect and debug the same way the user does.

### Decided, do not reopen

- **Own implementation.** Zed was studied as a design reference; no Zed crates or code.
- **Python first** (basedpyright + ruff, debugpy), then **Go** (gopls, Delve) and
  **Node.js with TypeScript, JavaScript and Vue** (vtsls or typescript-language-server,
  the Vue language server, js-debug), each run against its real tools. Rust is registered
  where it costs nothing and is otherwise later work.
- **Nothing is downloaded unasked.** A tool is looked for at the path the user set, then
  where its installer puts it, then on `PATH` (`code::toolchain::Toolchain`): the
  checkout's virtual environment for Python, `node_modules/.bin` of the file's folder and
  of those above it up to the repository's top for Node packages (`node_tool`), `GOBIN`,
  `GOPATH/bin` and `~/go/bin` for what `go install` builds (`go_tool`). A missing tool is
  reported by name with what to install, and the project's "Language tools" page installs
  it when the user presses its button (decided 2026-12-08, replacing "nothing is
  downloaded"): the install is an ordinary run in a terminal tab, never a silent one.
- **The interpreter comes from the project's terminal setup** (its venv), with `.venv` /
  `venv` found even when terminals do not activate one.
- **No telemetry, no network calls** from any of this.
- **Out of scope:** VS Code `tasks.json` / `launch.json` import, any external-IDE bridge,
  rename, code actions, multiple cursors, remote projects (local checkouts only for now).
- **No new window region.** Everything goes into surfaces that exist: the file pane's header
  and gutter, the terminal dock, the right panel, the footer, quick open, project settings.
- **Fork hygiene.** New code lives in its own modules; `shell.rs`, `file_editor.rs` and
  `input/code.rs` get thin hooks only, as with the Database view.

## 2. Layout

```
crates/socode-core/src/code/
  wire.rs        Content-Length framing shared by LSP and DAP
  toolchain.rs   a checkout's venv, interpreter and tool lookup
  languages.rs   what a project is written in, and its corrections
  environments.rs  a checkout's Python virtual environments
  spawn.rs       one resolved process to start
  run/           run configurations, variables, built-in Python tasks
  lsp/           language server client, registry and manager
  dap/           debug adapter client, session model, breakpoints
crates/socode-gpui/src/
  code_insight/  diagnostics, navigation, hover, completion in the file editor
  run_ui/        header and gutter run buttons, dock run tabs, footer chip, settings
  debug_ui/      breakpoints in the gutter, the debug dock tab
```

Core conventions: plain threads and channels as in `db_bridge.rs`; events reach the
UI over `async_channel`; child processes go through `process::configure_child` and are
killed when their owner is dropped. Every part has unit tests against a scripted fake
peer. Tests that need real tools pass trivially without the variable that names them:
`SOCODE_TEST_PYTHON` (a venv interpreter with basedpyright, ruff, debugpy and pytest
installed), `SOCODE_TEST_GO_BIN` (a folder with `gopls` and `dlv`; `go` on `PATH`),
`SOCODE_TEST_NODE_MODULES` (a `node_modules` with `@vtsls/language-server`,
`@vue/language-server`, `typescript`, `vue` and `tsx`) and `SOCODE_TEST_JS_DEBUG`
(js-debug's `dapDebugServer.js`; `node` on `PATH`). The GPUI tests reach Delve and
js-debug the way the app does, so they also want `GOBIN` and `SOCODE_JS_DEBUG` set to
the same places.

## 3. Run

Everything is in `socode_core::code::run` (re-exported from its `mod.rs`); no UI, no
terminal. The dock executes the resolved `Spawn`; MCP tools use the same calls.

**Configuration and storage.** `RunConfig { id, name, command, args, cwd, env }`, all
strings as typed, camelCase in JSON. `command` (+ `args`, appended) is a command line split
by shell rules (`shlex`); no shell runs it, so pipes need `sh -c '…'`. `cwd` is empty (the
checkout), relative to the checkout, or absolute. `env` is `KEY=VALUE` lines
(`terminal_setup::parse_environment`). A project keeps `ProjectRuns { configs, last_used,
test_runner, groups }` with `add` (assigns the id) / `update` / `remove` / `move_to` / `get` /
`mark_used` / `last_used` / `normalized` / `is_empty`. Configurations are defined **per
project and resolved per checkout**. They are saved beside the terminal setup, in the
workspace state: `Workspace::project_runs: HashMap<project_path, ProjectRuns>`, normalized
on restore, an empty entry dropped.

**Groups.** `ProjectRuns::groups` holds `RunGroup { id, name, order, on_failed_start,
on_member_exit, members }` (camelCase, every field defaulted, absent from the saved JSON
while empty, so older state loads and older builds ignore it). A group is not a process: its
`GroupMember { config, label, mode, wait, timeout }` entries name ordinary configurations of
the project, `label` remembers the configuration's name so that a member whose configuration
is gone can still be named, and `mode` is `MemberMode::Run` (default, omitted from saved JSON)
or `MemberMode::Debug`. Deleting a configuration removes it from the groups
(`ProjectRuns::remove`); `normalized` drops unnamed groups and duplicate members and refreshes
the labels. Settings, all decided by the group (defaults first): `StartOrder` `Sequential` /
`Parallel`; `OnFailedStart` `DoNotStartRest` / `StopGroup` / `Continue` (a member fails to
start when it cannot be resolved, ends before its wait is over, or its wait times out);
`OnMemberExit` `LeaveOthers` / `StopGroup`; per member `Wait` `None` / `Seconds(n)` /
`Port(p)` (a TCP port on 127.0.0.1) with a `timeout` in seconds (default 60) that applies to
a port. Waits only count in a sequential group.

`Sequence::new(&RunGroup, label_of)` is the rules as a state machine with no processes and no
clock; `begin()` and `event(GroupEvent)` return `GroupAction`s for the caller to carry out.
Events: `Started(i)`, `StartFailed(i, why)`, `Exited(i, code)`, `Stopped(i)` (by hand: never
a failure, but a sequential group waiting on that member stops starting), `WaitMet(i)`,
`WaitTimedOut(i)`, `StopAll`. Actions: `Start(i)` (the caller reports `Started` at once for a
member that runs already, so a second press only starts the missing ones), `Wait(i, wait,
timeout)`, `Stop(members)` (last member first), `Reveal(i)`, `Notice(sentence)`, `Up`. A
member whose configuration is gone is skipped with a notice naming it; a group with none left
(or none at all) is an `Err` sentence from `new`. `port_open(port)` is the short blocking
connect the caller polls from a background thread.

**Variables.** `$FILE`, `$RELATIVE_FILE`, `$FILE_DIR`, `$FILE_NAME`, `$FILE_STEM`,
`$CHECKOUT`, `$PROJECT`, `$SYMBOL`, `$ROW`, `$COLUMN`, `$SELECTED_TEXT`, `$PYTHON`,
`$MODULE`; also as `${NAME}`; `$$` is a dollar sign. They are filled in after splitting, so
a path with spaces is one argument, quoted or not, and they work in `cwd` and `env` values
too. A dollar sign before any other name (`$HOME`, `$1`) is left as typed. `RunContext {
checkout, project, file, symbol, row, column, selected_text }` carries what the caller
knows (`row`/`column` from 1, as shown); `$PYTHON` comes from the `Toolchain`, `$MODULE`
from `module_path(file, checkout)`: the file's folders are followed upwards while they hold
an `__init__.py`, the checkout being the limit.

**Resolution.** `resolve(&RunConfig, &RunContext, &Toolchain) -> Result<Spawn, Unresolved>`.
`Unresolved::Needs(Variable)` means the context lacks a value: the configuration is **not
offered** (`offered(&ProjectRuns, &RunContext, &Toolchain)` filters the list); `Empty` and
`Unbalanced` are mistakes to show in settings (`Display` gives the sentence). `Spawn::env`
holds only the configuration's variables, plus `VIRTUAL_ENV` and `PATH` when the command
explicitly names an interpreter inside a virtual environment (without overriding user-set
variables); the starter applies `Toolchain::environment` first. A program that is exactly
`python` or `python3` becomes the checkout's interpreter; an explicit Python or pytest path
such as `./venv3.14/bin/python` is resolved lexically against the action's effective `cwd`
without following symlinks. `debuggable_python(&RunConfig)` unwraps a plain shell Python
action into a non-shell configuration for all debug entry points.

**Built-in tasks.** `builtin_tasks(&RunContext, TestRunner) -> Vec<RunConfig>` for the
focused file, most specific first; `ProjectRuns::test_runner` is `Pytest` (default) or
`Unittest`. Tasks are ordinary `RunConfig`s with ids `builtin:<language>:<kind>:<target>`
that name the file from the checkout and the interpreter as `$PYTHON`, so `mark_used` can
store one and it repeats in any checkout.

| Target | Command | cwd |
|---|---|---|
| Python file | `$PYTHON <rel>` | checkout |
| … in a package | `$PYTHON -m <module>` | module root |
| pytest file / class / test | `$PYTHON -m pytest <rel>[::Class][::test]` | checkout |
| unittest file / class / test | `$PYTHON -m unittest <module>[.Class[.test]]` | module root |
| Go | `go run .`, `go test .`, `go test -run '^Name$' .` | file's folder |
| JS/TS file | `node <rel>`, or `npx --no-install tsx <rel>` where tsx is installed | package folder |
| JS/TS test file / suite / test | by the package's runner: `npx --no-install vitest run [-t <pattern>] <rel>`, `… jest`, `… mocha --grep`, else `node --test [--test-name-pattern=^name$] <rel>` | package folder |
| `package.json`, `.vue` | the package's scripts as `<npm\|pnpm\|yarn\|bun> run <script>`, the manager chosen by the lockfile | package folder |

A Go file that is not in `package main` offers `go test .` only. The package of a
JavaScript file is the nearest folder with a `package.json`; its runner is the first of
vitest, jest and mocha among its dependencies. A test's name is matched whole, with the
titles of the `describe` calls around it (`Runnable::class_name` joins them with
`JS_SUITE_SEPARATOR`, since a title is free text). Nothing is installed by a task:
`npx --no-install` fails with npm's own sentence when the runner is not there.
| Rust | `cargo run`, `cargo test [mods::name]` | file's folder |
| JS / TS | `node <rel>` / `npx tsx <rel>` | checkout |

A Python test file is `test_*.py` or `*_test.py` (`is_python_test_file`); in one, a
`context.symbol` naming a test puts that test first. unittest cannot address a function
outside a class, so that marker has no task under it.

**Runnables (gutter markers).** The UI detects, core maps:
`runnable_tasks(&Runnable, &RunContext, TestRunner) -> Vec<RunConfig>` with `context.file`
the marker's file; the first task is the click, the rest the menu. `Runnable { kind, name,
class_name, row }`; `class_name` is the enclosing classes outermost first joined with `::`
(Rust: enclosing modules); `row` is from 0 and only places the marker. Detection rules:

- `PythonTestFunction`: only in a test file; a `def`/`async def` (decorated or not) whose
  name starts with `test`, either at module level or directly in a test class.
- `PythonTestClass`: only in a test file; a class whose name starts with `Test`, or with a
  base whose text ends in `TestCase`; at module level or nested in another test class. The
  editor leaves out a `Test…` class that has an `__init__` and no `TestCase` base, as
  pytest does.
- `PythonMain`: any `.py` file; a module-level `if` whose condition compares `__name__`
  with the string `__main__` (either quote, either order). `name` is the file name.
- `GoTest`: `func TestXxx(…)` in `*_test.go`. `GoMain`: `func main()` in `package main`.
- `RustTest`: a function with a `#[test]` (or `#[tokio::test]`) attribute. `RustMain`:
  a top-level `fn main()`.

**Running registry.** `registry()` is the app's `Registry` (cloneable, any thread).
A terminal run: `register(spawn, checkout, StartedBy::User | Agent(session))` → `RunId`,
then the terminal reports `set_pid`, `append_output` (raw text; escape codes are stripped)
and `finish(code)`. `stop(id)` only marks the run and emits `RunEvent::StopRequested`; the
terminal ends the process and calls `finish`, which then yields `RunState::Stopped`
instead of `Exited(code)`. `subscribe()` gives an `async_channel::Receiver<RunEvent>`
(`Started`, `Output`, `Changed`, `StopRequested`, `Removed`); `get` / `list` return
`RunInfo` snapshots (state, pid, times, `headless`, `stop_requested`, and `url`: the first
local address the output announced). `output(id, from)` returns the plain-text tail after
an offset (about 256 KiB kept) with the offset to continue from. The last 40 finished runs
are kept; `remove` forgets one.

**Headless runs.** `start_headless(spawn, checkout, started_by, &toolchain)` starts the
process itself (own process group, no stdin, stdout and stderr into the tail, app
environment + toolchain's + the spawn's, `PYTHONUNBUFFERED=1`). `stop` sends the group
SIGTERM, then SIGKILL after 2 s; `shutdown()` kills all of them at app quit.

**Ports.** `local_urls(text)` / `first_local_url(text)` find `http://localhost:5173/`,
`127.0.0.1:8000`, "Listening on port 3000" (as `http://localhost:3000`); only this
machine's addresses, `0.0.0.0` mapped to `127.0.0.1`.

## 4. Code insight

`code::lsp` is a headless Language Server Protocol client and the manager that runs the
servers. `lsp::Manager` is the only way in, for the editor and for the agents' tools alike.

**Servers** (`registry.rs`; language is decided by file extension, order is priority):

| Language | Server id | Looked for, in order | Asked for |
| --- | --- | --- | --- |
| Python | `basedpyright` | `basedpyright-langserver --stdio`, `pyright-langserver --stdio` | everything |
| Python | `ruff` | `ruff server` | diagnostics only |
| TS/JS (+x), Vue | `typescript` | `vtsls --stdio`, `typescript-language-server --stdio` | everything |
| Vue | `vue` | `vue-language-server --stdio` | everything it has |
| Go | `gopls` | `gopls` | everything |
| Rust | `rust-analyzer` | `rust-analyzer` | everything |

(based)pyright gets the interpreter as `python.pythonPath` and `diagnosticMode:
openFilesOnly` through `workspace/configuration`, so a monorepo is not analysed whole.
A path the user set for a server id (`ManagerOptions::tool_paths`) is used or nothing is.
Each spec says where its executable is looked for (`Lookup`: `Path`, `NodePackage`,
`GoInstall`; `places()` is the phrase a missing-tool notice uses). Python, Go, TypeScript,
JavaScript and Vue have been run against their real servers and are on. Rust has not: it
is off by default and a project switches it on in its "Code insight" settings page (group
"Other languages - not yet verified"). A language that is off has no server, no
providers, no chip entry and no missing-tool notice, for the editor and for the agents' tools.

**Vue.** A `.vue` file is opened in two servers. The Vue server (v3) answers for the
template and asks for everything about the script through a `tsserver/request`
notification (`[[id, command, arguments]]`); the client reports it as
`ClientEvent::TypeScriptRequest` and the manager passes it to the TypeScript server of the
same root and toolchain as `workspace/executeCommand` `typescript.tsserverRequest`,
answering with `tsserver/response` (`[[id, body]]`) from a thread of its own, since it
waits for that server to be ready. The TypeScript server is given the Vue plugin
(`@vue/typescript-plugin`, found inside the installed `@vue/language-server`) in its
settings (vtsls) or initialization options (typescript-language-server), so that it reads
`.vue` files. Where two servers answer for one file, a question the first answers with
nothing goes to the next (`locations`, `hover`), completions are merged, and a
completion is resolved by the server it came from.

**Saves.** `Manager::saved(path)` sends `textDocument/didSave` to the servers that asked
for it; gopls looks at the module again then.

**Root and identity.** The root is the nearest folder at or above the file, inside the
checkout, holding one of the server's markers (`pyproject.toml`, `setup.py`,
`package.json`, `go.mod`, `Cargo.toml`, ...), else the checkout. One process per (root,
server id, toolchain). A file outside the checkout (a library reached by go to
definition) joins the server that pointed at it, else the checkout's most recently used
server of that kind; it never starts a server rooted outside.

**Lifecycle and memory.** Servers start on the first `open`, off the caller's thread;
documents opened meanwhile are sent when the handshake is done. Each server counts its
open documents. With none left it is stopped after `idle_period` (5 minutes), and at most
`max_servers` (6) are alive: idle ones are stopped least recently used first; servers with
documents are never stopped for the cap, so it can be exceeded. Each server leads its own
process group and the group is killed, since basedpyright is a launcher that runs node:
memory for `ServerStatus::pid` is the sum over that group. A failed start is retried on
the next `open`, three times, then only by `restart_server`.

**API** (`Manager` is `Clone + Send + Sync`; paths are absolute; offsets are UTF-8 bytes):

- Never wait (fine on the UI thread): `open(path, text, &DocumentContext)`,
  `change(path, text)` (whole text), `close(path)`, `is_open`, `diagnostics(path)`,
  `triggers(path)`, `statuses()`, `stop_server(id)`, `restart_server(id)`,
  `subscribe()`, `sweep()`, `coverage(path, &context)`, `document_text(path)`. `open` is counted: every `open` needs its `close`, and a
  second opener does not replace the text.
- Wait for a server, at most `request_timeout` (10 s) for it to start plus the same for
  its answer, so call them on a background thread, each with a `CancelToken` whose
  `cancel()` returns the call at once: `definition`, `references`, `hover`, `completion`,
  `resolve_completion`, `signature_help`, `document_symbols`.
- `diagnostics_settled(path, timeout)` waits until every server has reported on the
  current text. `with_file(path, &context, |manager| ...)` is for one-off questions about
  a file nobody has open: it opens from disk (or joins the editor's copy) as one step under
  the manager's lock, asks, closes. `with_running_file(path, &context, owner, ..)` is the same
  without starting a server (`LspError::NoServer` when none runs), and
  `start_servers(path, &context, owner, wait)` starts them and leases them to `owner` for 15
  minutes past its last use. `stop_all()` blocks for about a second: every server is asked to
  shut down at once and its process group is killed after, so it is for the quit and not for
  the UI thread. A reopened document's `version` carries on from its last open.
- `subscribe()` returns an `async_channel::Receiver<LspEvent>`:
  `DiagnosticsChanged { path }` (then read `diagnostics(path)`) and
  `ServerChanged(ServerStatus)`. States: `Starting`, `Ready`, `Indexing { title }` (from
  `$/progress`), `Failed { message, log_tail }`, `Stopped`, `ToolNotFound { looked_for,
  hint }`. A stopped or missing server nothing uses is reported once and then forgotten.

**Results** carry paths and `Span`s of `Point { line, column }`, the column in bytes.
Lines follow the protocol (`\n`, `\r\n` and lone `\r` all end one), so convert with
`LineIndex::new(text).offset_of(text, point)` rather than by counting lines yourself.
Positions are exact for UTF-16 servers (and UTF-8, which is negotiated when offered);
for files that are not open the text is read from disk to count. Diagnostics from all
servers of a document are merged in document order, each with `server` (`basedpyright`,
`ruff`) and the server's own `source` and `code`. Completion items come with snippet
syntax already reduced to plain text, since snippets are declined in the handshake.

**For the interface.** `document_diagnostics(path)` gives an open document's diagnostics
per server with the document version each report is about, and a report on a newer text
is announced (`DiagnosticsChanged`) even when it says the same as the last, so the editor
never lays a report over a text it was not made for. `set_project_settings(project,
ProjectSettings { disabled, disabled_servers, tool_paths })` and `set_limits(Some((idle,
max_servers)))` change a running manager: a disabled project's documents are not opened at
all (by the editor or by an agent's tool), a server switched off is left out, and a
project's executable wins over `ManagerOptions::tool_paths`. Both apply to documents
opened and servers started afterwards. A file inside the checkout's own virtual
environment counts as a library: it joins the server that pointed at it, or the
checkout's most recent one, like a file outside the checkout. The scripted server
(`lsp::fake`) is public behind the `test-support` feature for the interface's tests.

A server that takes ranges (`textDocumentSync` 2) is sent the one stretch that differs
between the old and the new text; others get the whole text. Diagnostics are pulled once
edits have paused 250 ms, and a pull in flight is cancelled by an edit to its document.
A server that dies while running is started again by the next edit to one of its
documents, up to three deaths within ten minutes; after that it waits for a restart by
hand. basedpyright runs with `autoImportCompletions` off: with it on, a checkout of a few
thousand files gives lists of over a megabyte after five seconds and the server runs out
of memory. `scripts/perf/lsp_completion_bench.py` measures this on a real checkout.

**Not there:** `didSave`, file
watching, workspace symbols, rename, code actions, formatting, semantic tokens, and
`workspace/applyEdit` (refused). Changing the settings or the toolchain needs the
documents reopened and the servers stopped, which the interface does.

## 5. Debug

`code::dap` is headless. The pane and the MCP tools call `Manager`, `Session` and
`BreakpointStore`; nothing else needs to be touched.

**Adapters.** `Adapter` (trait) + a static registry (`adapters()`, `adapter(id)`):
`Debugpy`, `Delve` and `JsDebug`. An adapter gives: how to start it (`AdapterStart`,
stdio or a TCP port), the launch request for a `Spawn`, the attach-by-pid request, its
names for the exception filters, where a child session connects, the languages whose
files hold its breakpoints (`languages()`; `dap::debugs(language)` asks all of them,
`DEBUGGABLE` finishes "there is a debugger for …") and whether it only launches
(`launcher()`). LLDB would be one more `impl Adapter`.

- **`Debugpy`** runs `<python> -m debugpy.adapter` over stdio through `Adapter::locate_for`.
  When the launch request names an explicit interpreter path (`python`), it validates that
  interpreter, checks `debugpy` there first (falling back to the project's own virtual
  environment for the adapter alone if the action's environment lacks `debugpy`, never to
  the system Python), and always launches the debuggee with the action's interpreter and
  virtual environment variables (`Adapter::prepare_request`). When no interpreter is named,
  it uses `Toolchain::python()`. If `debugpy` is missing, `DapError::ToolMissing { tool:
  "debugpy", hint }` names the checked environment and its install command.
- **`Delve`** (`delve.rs`) runs `dlv dap --listen=127.0.0.1:<port>` (`go_tool("dlv")`) in
  the run's folder and connects to it. `go run [build flags] <package|files> [args]`
  becomes `mode: debug`, `go test [flags] [package]` `mode: test` with the test flags as
  `-test.*` arguments; build flags go to `buildFlags`, with `-buildvcs=false` added since
  Delve builds with `go build`, which stamps the binary and fails where the repository
  cannot be read. Delve starts the program itself and has no terminal to give it: output
  comes as the session's (`outputMode: remote`) and the program has no input. A build
  that fails refuses the launch and prints the compiler's words as output.
- **`JsDebug`** (`js_debug.rs`) runs `node <dapDebugServer.js> <port> 127.0.0.1`. It is
  looked for at `SOCODE_JS_DEBUG` (the script or the folder the release archive unpacks
  to; when set, that or nothing), then as `js-debug-adapter` / `js-debug` on `PATH`, then
  in `~/.local/share/js-debug`, Mason's package folder and the VS Code family's app
  bundles. `node [options] file [args]` becomes `program` + `runtimeArgs` + `args`;
  `npx`, `npm`, `pnpm`, `yarn`, `tsx`, `vitest`, `jest`, `mocha` and the like become
  `runtimeExecutable` + `runtimeArgs`, and the Node processes they start are followed.
  `-e`, `-p`, `--inspect*` and Bun or Deno are not debugged.

**Launchers.** js-debug's first session only starts the program: every Node process is
debugged in a session the adapter asks for with the `startDebugging` reverse request, on
the same port (`Setup::endpoint`), nested where a process starts another (npx → tsx →
node). Such a root never stops and its breakpoints are verified in the children, so it
reports no breakpoint statuses itself. `Session::is_launcher()`, `lead()` (the stopped
child, else the newest live one) and `wait_for_lead` are how a caller finds the session
to read and steer; the pane's `Model::selected()` and the agents' tools both go through
them. js-debug sends no exit code. It names a top-level function `global.<name>` and
gives each block its own scope before the function's, so `stack_with_locals` gathers
every scope the adapter marks as locals (`Scope::locals`), a name counting once.

**Ports.** `free_port()` asks the system for a free port and remembers the last 64 it
gave out: two sessions starting together were otherwise handed the same port, and one
talked to the other's adapter.

**Run → debug.** `derive(&Spawn, &LaunchOptions) -> Option<DebugRequest>`:
`python file.py …` → `program`; `python -m mod …` / `-mmod` → `module`; `python -c code` →
`code`; `pytest …`, `py.test …`, `python -m pytest …` → `module: pytest`. Interpreter
options (`-u`, `-X dev`, `-W error`) go to `pythonArgs`; an interpreter named by path goes
to `python`, a bare `python` means the adapter's own. `cwd` and `env` are the spawn's.
Each adapter is asked in turn; `None` for anything none takes (`uv run …`, `python` with
no program, `-m debugpy`, `node -e`, `cargo test`).
`LaunchOptions { console, just_my_code: true, stop_on_entry: false, subprocesses: true }`.
`attach_to_process(pid, cwd, &options)` builds the attach-by-pid request; it is untested
against a real process (debugpy injects with lldb, which macOS may refuse).

**Console.** `Console::IntegratedTerminal` (default): debugpy sends `runInTerminal`; the
session emits `SessionEvent::RunInTerminal(TerminalRequest)` and keeps it in
`pending_terminal()`. The pane starts `request.spawn` (command, args, cwd, env to add to the
checkout's) in a terminal tab and calls `request.started(Some(pid))` or `.failed(reason)`;
the session stays `Starting` until then. `Console::InternalConsole`: debugpy starts the
debuggee and its output arrives as `SessionEvent::Output` / `session.output()`; for agents
and tests.

**Session.** States: `Starting`, `Running`, `Stopped(Stop { reason, thread_id, frame_id,
path, line, exception })`, `Terminated { exit_code }`. A start that fails ends in
`Terminated` with `failure()` set. Three kinds of call:
- *Cache, immediate, any thread:* `state()`, `cached_threads()`, `cached_stack(thread)`,
  `cached_scopes(frame)`, `cached_variables(reference, page)`, `output()`, `children()`,
  `driver()`, `supports(capability)`. On every stop the threads and the stopped thread's
  stack are fetched before the stop is announced. Frames, scopes and variables are dropped
  when the debuggee runs again.
- *Control, returns at once, runs on the session's worker thread:* `resume`, `pause`,
  `step(StepKind, thread)`, `terminate`, `disconnect`, `refresh(Refresh::…)`. A failure
  arrives as `SessionEvent::Failed { action, message }`.
- *Blocking, for background threads and MCP tools (10 s per request):* `threads()`,
  `stack(thread)`, `scopes(frame)`, `variables(reference, Option<Page>)`,
  `evaluate(expr, frame, Repl | Hover | Watch)`, `set_variable(reference, name, value)`,
  `stack_with_locals(frames)`, `wait_for_stop(timeout)`, `wait_for_exit(timeout)`,
  `continue_and_wait(timeout)`, `step_and_wait(kind, timeout)`. A wait that runs out returns
  `DapError::StillRunning`; the session is unaffected.

`subscribe()` gives each caller its own `async_channel::Receiver<SessionEvent>`:
`StateChanged`, `Stopped`, `Terminated`, `Threads`, `Stack`, `Scopes`, `Variables`, `Output`,
`RunInTerminal`, `ChildStarted`, `DriverChanged`, `Failed`. Events before the subscription
are not replayed: subscribe, then read `state()` and `pending_terminal()` once.
Capabilities are followed: hover evaluation, `setVariable`, conditions, hit conditions and
log points are only used when announced; debugpy cannot page variables, so a `Page` is cut
on our side.

**Child sessions.** `initialize` announces `supportsStartDebuggingRequest`, so debugpy 1.8
sends a `startDebugging` request per subprocess (the older `debugpyAttach` event is handled
the same way). The parent connects a second client to the adapter's TCP port, attaches with
the given configuration, and lists the result under `children()`; it shares the breakpoint
store, origin and driver, and ends with its parent. `Manager::get(id)` finds children too.

**Breakpoints.** `BreakpointStore` (cloneable handle, all calls cheap): `toggle`, `set`,
`remove`, `clear`, `in_file`, `files`, `exceptions` / `set_exceptions(ExceptionFilters {
raised, uncaught })`, `lines_changed(path, start, removed, inserted)` for the editor,
`to_json(under)` / `load_json`, `subscribe()` → `BreakpointChange::{File, Status,
Exceptions}`. Each `Breakpoint` has `line`, `enabled`, `condition`, `hit_condition`,
`log_message` and a runtime `status`: `Idle`, `Verified { line }` (the line the adapter
placed it on; draw it there) or `Rejected { message }`. Sessions send every file at start and
a file again on each change, and write the answers back; statuses return to `Idle` when a
top-level session ends.

**Manager.** `Manager::new(store)`; `start(&Spawn, &Toolchain, &LaunchOptions, Actor)`,
`start_request`, `restart(id)` (ends the session and starts its request again in the same
slot, new id; debugpy has no in-place restart), `sessions()`, `get(id)`, `remove(id)`,
`stop_all()`, and `stop_all` on drop. `start` and `restart` block for the adapter's start.
`subscribe()` gives an `async_channel::Receiver<ManagerEvent>` of `Added(id)` / `Removed(id)`
for top-level sessions, whoever starts or ends them (a restart is `Removed` then `Added`;
nothing is replayed, so read `sessions()` once after subscribing).
Ending a session sends `disconnect`, kills the adapter's process group and, for a debuggee
the adapter started itself, the debuggee's group. `Actor::{User, Agent(id)}`:
`session.origin()` is who started it, `driver()` who steers it, `take_over(actor)` changes
the driver (children included). The core does not refuse calls from a non-driver; the MCP
layer checks `driver()` before acting.

**Known behaviour.** With the `uncaught` filter on (the default), debugpy also stops on
`sys.exit(n)` for `n != 0`, as `SystemExit: n`. Windows: the debuggee is not force-killed.

## 6. Interface

- **File header:** location crumbs (`file › class › function`), back/forward, a run button
  with a configuration menu, a debug button, an error count.
- **Gutter**, left to right: breakpoint, run marker, line number, fold arrow, git bar.
- **Dock:** one tab per run (status dot, rerun, stop); one tab per debug session with stack,
  variables and console columns and the step controls in its header; the debuggee's output
  is an ordinary terminal tab beside it, and is copied into the console.
- **Debug toolbar:** the same step controls floating over the window while a session lives,
  whichever dock tab is in front.
- **Right panel:** an Outline tab; find-usages results in the project search's result form.
- **Footer:** a chip for language servers (state, memory, stop); the Memory panel lists the code features' processes with their memory and a Stop.
- **Quick open:** `Run: …` commands and symbol search.
- **Agent-driven debugging:** the session's rail row says where it stopped; the debug tab
  says the agent is driving and has a Take over button.

### Shell extension points

The features never edit `shell.rs`. They call `crate::code_shell` (`src/code_shell/`),
whose shell side is `shell/code_shell.rs`; `shell.rs` and its siblings hold one-line hooks
(the frame, the dock header, the footer, the project menu, the rail row). Each feature
installs itself with one line in `code_shell::register`, called once from `main.rs`.

| Module | What a feature gets |
| --- | --- |
| `dock` | `run(RunRequest, window, cx) -> Entity<Run>`: a dock tab whose child is the given process (`code::spawn::Spawn`), with the checkout's terminal environment and venv. `Run` has `state()`, `pid()`, `tail()`, `exited()`, `stop()`, `rerun()` and emits `RunEvent::{Started, Output, Exited, Closed}`. `add_tab(DockTab, …) -> DockTabHandle`: a tab showing a feature's view, with header controls, a close callback and its `DockPlacement`; `reveal`, `close`, `set_title`, `set_busy`, `find_tab`. |
| `panel_tabs` | `show(PanelTab, cx)`, `remove(id, cx)`, `reveal(id, window, cx)`: a right panel tab beside Explorer and History. |
| `chips` | `register(FooterChip, cx)`: a footer chip drawn while its `state` returns something, with a list on click. `code_shell::refresh(cx)` redraws it. |
| `processes` | `register(pid, label, kind) -> Registration`: a child process listed in the footer's Memory panel with its memory and a Stop. |
| `commands` | `register_commands(id, source, cx)` for the `>` palette; `register_mode(Mode, cx)` for a prefix mode (`@`) with asynchronous rows. |
| `settings` | `register(SettingsPage, cx)`: a row in the project menu opening the feature's form in the project dialog; `PageHost::save` stores a JSON value per project and page, `settings::value` reads it. `SettingsPage::languages` limits a page to projects written in those languages. |
| `context` | `focused_checkout`, `focused_file`, `checkout_for_path`, `checkout_for_pane`, `terminal_setup`, `toolchain`, `open_file`, `open_url`; `events(cx)` emits `CodeEvent::{ProjectOpened, ProjectClosed, CheckoutAdded, CheckoutRemoved, FocusedFileChanged}`; `on_quit(cx, f)`. |
| `overlays` | `add(AnyView, cx)`: a view floating over the window, above the layout and below menus and dialogs, from then on; it draws an empty element while it has nothing to show. Not drawn in Browser mode or over Settings. |
| `rail` | `set_status(session, text, cx)`, `clear_status(session, cx)`: a status on the session's rail row in place of its age. `session_label(session, cx)`: the session's title as the rail shows it. |

How it is built:

- **A run or view tab is a `Terminal` entity** in the dock's own list (`terminal/run.rs`,
  `terminal/hosted.rs`), so selection, reorder, close, close-others and moving the dock
  work unchanged. A run's PTY is wrapped to copy its output out; the copy is stripped of
  escape sequences and capped at 64 KiB. Stop sends SIGTERM to the process group and
  SIGKILL after three seconds. Neither kind of tab can be pulled out into a pane, and
  neither is saved (`TerminalDock::transient`): a restart reopens the shells only.
- **Registries are GPUI globals** read while the shell draws; a contribution changes what
  is drawn at the next frame. Processes are a process-wide list, usable from any thread.
- **The context is a snapshot** refreshed once a frame, so lookups are safe from anywhere;
  events are the difference between two snapshots.
- **Calling rules.** A function taking a `Window` borrows the shell: call it from a
  feature's own entities, tasks and click handlers, not from `FooterChip::state` or
  `items`. Callbacks the shell makes with a `Window` (a picked command or chip row, a
  settings page being built) run after the shell's update, and may call anything.
  `code_shell::in_window(cx, f)` supplies the window to a task that has none.
- **Tests.** A run starts a real process even under test, so a test that makes one calls
  `cx.executor().allow_parking()`. `shell/code_shell_tests.rs` drives every extension
  point with a fake feature and is the place to copy a usage from.

Not covered: feature tabs do not appear in the Original layout's sidebar tool tabs, and
the rail status shows in the project rail's tree only.

### Editor extension points

The three parts draw in the file editor through `crates/socode-gpui/src/code_editor/`
and never edit `input/code.rs` or `file_editor.rs`. Everything is UI-thread GPUI code;
a provider returns at once and hands back a `Task` for anything that waits. An editor
nothing is installed on allocates none of this and looks as before (review, consoles,
notes).

**The hub** (`code_editor::hub(cx) -> Entity<Hub>`, one per application) is where editors
and features meet.

- *Document events:* `cx.subscribe(&hub, |.., event: &DocumentEvent, ..|)` delivers
  `Opened`, `Changed`, `Saved`, `Closed` with `doc: Rc<DocumentInfo>` (absolute `path`,
  checkout `root`, `language`), the full `text` and a `version` that starts at 1 and
  grows by one per `Changed`. Changes are sent 200 ms after typing pauses, and always
  before a save and before any provider is asked. `hub.open_documents()` lists what is
  open for a subscriber that starts late.
- *Per-file state*, keyed by path and mirrored into every editor on that file, now or
  when it opens: `set_diagnostics(path, source, version, items)`,
  `set_gutter_marks(path, slot, marks)`, `set_line_decorations(path, source, lines)`,
  `set_inline_notes(path, source, notes)`, `reveal(path, row)`. Rows are zero-based,
  diagnostic ranges are bytes of the text at `version`. The editor carries all of it
  through edits (diagnostics with `Edit`, rows with `RowShift`) until it is replaced.
  A diagnostics list for a version the document has left is dropped.
- *History:* `jump(from, to)`, `back(current)`, `forward(current)` over `Location`
  (path, one-based line and column), 50 entries.
- `set_references_handler` takes "Find usages" results instead of the editor's list.

**Providers** are traits a feature implements and installs through
`code_editor::register(cx, |doc, providers, cx| ...)`, which runs for every file editor
(and again for open ones), or per editor with `Input::set_editor_providers`:

| Slot in `Providers` | Trait | Asked |
|---|---|---|
| `completion` | `CompletionProvider` | 100 ms after a word character or one of its trigger characters, or Ctrl+Space, and only when its last answer does not cover the word being typed; answers the caret has left are dropped; items are narrowed and ordered by the editor |
| `hover` | `HoverProvider` | mouse at rest 350 ms on a word, or F1 at the caret |
| `signature` | `SignatureProvider` | on `(` and `,`, then at every caret move until it answers `None`; Ctrl+Shift+Space (Cmd+Shift+Space is the quick composer's) |
| `links` | `LinkProvider` | Cmd-hover (underline), Cmd-click, F12, Cmd+B (Ctrl+B off macOS; falls back to the sidebar when no provider is installed), context menu; when every definition target lies on the clicked/caret word itself, falls back to `ReferencesProvider` in the usages popup |
| `references` | `ReferencesProvider` | Shift+F12, context menu, and Go to Definition on a declaration |
| `breakpoints`, `run_markers` | `GutterProvider` | a press in its gutter column (`menu` first: a `GutterMenu` the editor opens at the press, else `click`); an edit moved its marks |
| `header` | `HeaderProvider` | every draw of the header: buttons, optional crumbs |

The built-in completers (QuickJS, the SQL console's) still answer when no provider is
installed or it returns nothing.

**Gutter**, left to right: breakpoint column, run column (14 px each, only while owned
or marked), line number, fold arrow. A left press on an empty breakpoint row arrives as
`GutterClick { mark: None, button: Left }`: toggle.

**Header:** back/forward arrows once there is history (Ctrl+- and Ctrl+Shift+-), the
file name followed by the crumbs of the caret's enclosing symbols, the problem count
(opens the file's problems; picking one jumps), contributed buttons, then Wrap.

**Symbols** (`code_editor::symbols`, Tree-sitter only): `outline(path, text)`,
`chain_at(&outline, offset)`, `enclosing(path, text, offset)` for Python, JavaScript,
TypeScript, Rust, Go, Java, C/C++ and Ruby, and `runnables(path, text)`: Python with
pytest and unittest rules plus the `__main__` guard, Go's `TestXxx` functions and the
`main` of `package main`, and the `test` / `it` / `describe` calls of JavaScript and
TypeScript whose title is written out (a string without escapes or a template with
nothing to fill in; `.only`, `.skip`, `.concurrent` and `.sequential` count, `.each`
does not). `run_ui::core_runnable` keeps the tests of files a runner collects
(`is_python_test_file`, `is_go_test_file`, `is_js_test_file`).
`FileEditor::outline()` is the open file's.

### Run in the interface

`crates/socode-gpui/src/run_ui/`, attached only through the extension points above.

**Starting** (`start.rs`). `run_ui::start(config, context, checkout, cx)`, `debug(…)`,
`start_for_agent(session, …)` and `rerun_last(cx)` all go through `begin(Request, cx)`,
which returns at once with an `Outcome` (a receiver of `Result<RunId, String>`): the focused
file is saved if it has edits, the configuration is resolved on a background thread with
the checkout's toolchain, and then on the UI thread the process gets a dock tab
(`code_shell::dock::run`) and an entry in `services().runs()`. The tab's events feed the
entry (`set_pid`, `append_output`, `finish`; a stop from the tab's header is recorded as
`Stopped`), the process is listed with `code_shell::processes`, and
`RunEvent::StopRequested` from the registry stops the tab, so an agent's `run_stop` and the
footer work on tab runs. A run that cannot be resolved or started shows the core's sentence
where the shell shows its own errors ("“Serve” cannot run. No file is focused.").

- *Run again while running:* starting the same resolved process (same command, arguments,
  folder and environment, same checkout, same starter) restarts it in its tab, as the tab's
  own rerun button does: the old process is killed and recorded `Stopped`, the new one is a
  new registry entry. The keyboard stays where it was. A different process of the same
  configuration (another `$FILE`) gets its own tab; that configuration's finished tabs are
  closed first, so they do not pile up.
- *Last run:* a user's run is stored with `ProjectRuns::mark_used` and saved; an agent's is
  not. `rerun_last` repeats the last resolved process of this app session.
- *Debug* resolves the same way and calls `code_shell::launch::debug`; it is not a run.

**Header** (`header.rs`). A Run button on files that have built-in tasks or whose project
has configurations, and a Debug button beside it while a debugger is installed. A click
starts the project's last run if it is offered here, else the first built-in task for the
file, else the first configuration; a built-in task counts as offered only in the file it
was made for, so the button follows the file while a user's configuration sticks. The
dropdown lists the offered actions, the file's tasks (the default ticked) and
"New action…". Clicks get the caret and selection from the editor; the dropdown is
listed from the document and the caret of the last draw, so a configuration that needs
`$SELECTED_TEXT` shows in quick open but not there.

| Key | Does | Where |
|---|---|---|
| Alt+Shift+R | Run the focused file's default | file editor |
| Alt+Shift+D | Debug it | file editor |
| Ctrl+Alt+R | Run the last run again | anywhere |

**Footer** (`footer.rs`, `dialog.rs`, `find.rs`, `scan.rs`, `actions.rs`). Actions and run
configurations are one thing: an action is a `RunConfig` of the project's `ProjectRuns` with an
icon, run through the user's shell (`shell`) when it was made in the action dialog, and a ready
check (`ready`: a port, seconds or nothing) that a sequential group waits for and whose port the
menu links to. The Actions button at the foot of the window shows "Actions", plus a green dot
and a count while something of the project runs; a press opens its menu: "Running" (a group is
one row with its running members indented under it, each with its port), "Groups" (a click
starts one), "Actions" (a click runs one, its tab shown only with "Show terminal for actions"
on), the focused file's built-in tasks under the file's name, "Ended" (the last runs that
ended, a failure with a red dot), then "New action…" and "Find actions in project…" with how
many new suggestions the project scan has. The menu is resized by dragging its left edge
(240 to 720 px wide), its top edge (from 80 px up to the window's top) or the corner between
them, and keeps its size across restarts; row commands get half of the extra width. A double
click on an edge returns to 240 px, or to the height of the rows. Rows carry buttons shown under the pointer (each
with a tooltip): edit, debug (a Python command line without shell operators is debugged as its
plain words), run, show output, restart, stop, open `localhost:port`. A project without
actions or groups lists up to four of the scan's suggestions with Add, and "All N found…".
The New/Edit action dialog has an Action | Group switch: on the Action side the scan's
technologies (Material file icons) and their suggestions, a click on one filling icon, name,
command, folder, environment, ready check and, for a server, the group; then the form, with
a Group select whose "New group…" goes to the Group side with the action ticked, and a folded
"Environment and ready check" section, which also holds the project's "Python tests run with"
choice when the project is a Python one. The Group side ticks actions in start order with what
each waits for and "If one stops". "Find actions in project…" lists every new suggestion by
technology (the sure ones ticked) and the groups the scan suggests for them. The scan
(`project_scan::scan`) runs off the UI thread when a project opens, when the footer first
draws it and when a dialog opens, and is kept per project in a global. Actions an earlier
build saved in `workspace.actions` (typed into a dock terminal) are moved into the project's
`ProjectRuns` once, at load (`Workspace::migrate_actions`). The button is drawn and its menu
built inside the shell's update, so `footer.rs` reads only globals and the quick open cache
(never `with_shell`), and a pick starts after the update (`window.defer`).

**Gutter** (`gutter.rs`). Python documents are searched off the UI thread on every open
and change (`symbols::python_runnables`), mapped to the core's `Runnable`s (tests only in
`test_*.py` / `*_test.py`, the `__main__` guard anywhere, nothing the project's test runner
cannot address) and pushed as `GutterSlot::Run` marks with tooltips. A click starts the
first of `runnable_tasks`; a right click lists them all, each again as "Debug …" with a
debugger installed. `$ROW` and `$SYMBOL` are the marker's.

**Configurations** (`settings_page.rs`). Project menu › "Run configurations…": the list
with add, duplicate, remove and move up/down, a form (name, command, arguments, working
folder, environment), the command line it comes to for the focused file or the sentence
saying what is missing, the variables, and pytest/unittest. List changes save at once,
typing with Save. The store is `Workspace::project_runs` through
`code_shell::settings::{runs, save_runs}`; a configuration with no command yet stays on
the page unsaved, and deleting a project drops its entry.

**Footer chip** (`chip.rs`, `output.rs`). "N running" while runs of the focused project
are running, hidden otherwise. Its list has those and the last eight that ended: label
(and worktree), state or exit code, time taken, and "you" or the agent session's title;
each row shows its tab, stops it, runs it again (as the user, in a tab) or opens the local
address it announced in the system browser, which never happens by itself. A run with no tab
(an agent's `run_start` with `wait_s`) opens a read-only dock tab that follows the registry's output.

**Agents' runs in the dock** (`start.rs`, `conversation/background_tasks.rs`). An agent's
`run_start` without `wait_s` is what keeps running (a server, a watcher): the bridge hands it
to the app through the registry's launcher (`Registry::start_in_tab`), and it opens as a dock
tab of the agent's, shown without taking the keyboard, which the user keeps after the turn.
With no window (or no answer in 15 s) it runs headless instead, and a late tab is never opened.
A shell command an agent backgrounded on its own (Claude's `run_in_background`) shows the ports
it listens on (`run::ports_of_commands`: `lsof` listeners whose process tree runs the command
under an agent CLI of this app) in the chat's background card, and stays the agent's task. Only
the row's terminal button moves it: the task is stopped and the command started again with the
user's login shell in a dock tab of the agent's, so the turn no longer waits on it. It never
moves by itself, since a test run that opens a port for a moment would be restarted and the
agent would not hear of its end.

**Groups** (`groups.rs`, `dialog.rs`). Pressing a group (footer, quick open)
builds a core `Sequence` for the project's group and carries it out: each start goes through
`start::begin_in`, the way a single configuration starts, with a tab title of
`<group>: <name>` (also the registry or debug session label); only the first member's tab is
revealed (the dock opens), none takes the keyboard, a member that fails is revealed, and a
member's start is not the project's last run. A `MemberMode::Debug` member starts under the
debugger through `code_shell::launch::debug` with the unwrapped `actions::debuggable`
configuration and is tracked by its `SessionId` alongside run members' `RunId`s; a member
saved as Debug whose action is no longer debuggable, or with no debugger installed, fails its
start with a sentence rather than running normally. A member of the same configuration already
running or being debugged in this checkout counts as started and is not restarted. A delay is
a timer and a port check a short connect retried every 250 ms on the background executor,
counted in tries against the timeout. The registry's `Changed` events and each debug session's
`Session::subscribe()` tell the sequence when a member ends: `Exited` (failure or "later exit"
by the group's settings) or `Stopped` (by hand; a debug session paused at a breakpoint counts
as running). One `Active` is kept per checkout and group while it starts or any member runs; a
press during the start is refused with a notice. The footer lists the project's groups, and a
group that is starting or has members running as one row in "Running" ("2 of 3 running",
"waiting for Backend") with Show output/debugger, Restart and Stop, its running and debugged
members under it (a debugged member wears the bug icon and a "debugging" / "debugging · paused"
label and is not listed a second time outside the group); the button's count still counts each
member. Notices (a failed start, a stopped group) use `start::notice`. Groups are made and
edited on the Group side of the action dialog, where each ticked member has a Run/Debug mode
control enabled for actions `actions::debuggable` accepts. Like the rest of the footer, the
group rows only read globals; a pick is deferred out of the shell's update.

**Quick open** (`commands.rs`). `Run: <name>` for every offered configuration and task,
`Run: <group>` for every group, `Run: Rerun last`, `Run: Stop <label>` per running run (a
group is one: `Run: Stop <group>`), `Run: New action…` and `Run: Find actions in project…`.

Not there: dragging to reorder configurations, a "running" state on the header button, an
"Open in browser" control on the run tab's own header (it is on the chip's row), and
markers for Go, Rust and JavaScript (their file tasks are in the header menu).

### Code insight

`code_insight/` is the language servers' face, built only on the extension points above.
`init` uses `services().lsp()`; `init_with(manager)` is the same over any manager (tests).

- **Documents** (`sync.rs`). The hub's `Opened` / `Changed` / `Closed` become the
  manager's `open` / `change` / `close`, one `open` per hub document however many panes
  show it. Only files the registry has a server for, up to the editor's lint limit
  (512 KiB) and with no line over 20,000 bytes. The `DocumentContext` comes from
  `services().context(path).document()`, built on a background thread and kept per
  checkout until the project's terminal setup changes. A file outside every checkout is
  opened under the checkout its pane came from, so a library reached by "Go to
  Definition" is served by the server that pointed at it.
- **Diagnostics.** On `DiagnosticsChanged` each server's list is converted with
  `LineIndex` against the text of the version it is about and stored in the hub under the
  server's id (`basedpyright`, `ruff`); a list about an older version is skipped. The
  message carries the rule code: `` `os` imported but unused (F401) ``.
- **Providers** (`providers.rs`), installed for every file with a server: completion
  (trigger characters from the manager; kind, detail, replace range, filter and sort
  keys, extra edits such as an import; documentation through `resolve_completion` when
  an item is selected), hover, signature help, definition (`navigable` asks for the
  definition) and usages. Each request is one blocking call on the background executor
  with a `CancelToken` cancelled when the editor drops the task. While a file's server is
  still starting, the requests the editor makes unprompted answer nothing at once
  instead of waiting. Paths in answers are respelled the editors' way when the server
  resolved a link in the checkout's path (`/private/var` for `/var`).
- **Completion while typing** has three sources, merged by `code_editor::merge_completions`
  and ordered by `code_editor::rank`:
  - *The file itself* (`code_editor/local_completion.rs`): the names the text defines and
    uses and the language's keywords, from one pass that knows comments, strings and the
    words that introduce a definition. It runs with the keystroke, so the list is there
    before any server answers, and a function of the same file never waits on one. After
    a dot its guesses are only used when no provider knows the object's members.
  - *The provider's last answer*, kept for the word it was given for
    (`Code::cached_completions`): more letters narrow it in the editor at once. The
    provider is asked again only when the answer was marked incomplete, when the word got
    shorter than it was at the answer, or on Ctrl+Space. basedpyright marks every list
    incomplete, so it is asked per pause in typing, but nothing waits on it.
  - *The provider*, 100 ms after the last letter.
  Order: how the typed letters match (the same word, a prefix, either without regard to
  case, the starts of the name's words as in `gpm` for `get_path_matches`, a run inside,
  scattered letters), then names defined in the file by how near they are used, then the
  provider's `sortText`; `__dunder__` names wait until an underscore is typed.
  Tab replaces the word the caret is in and Enter inserts; Enter on a word that is typed
  in full already breaks the line instead. A Python function taken from the list is
  written as a call with the caret between the parentheses and signature help asked for,
  except where it is only named (an import, a decorator). Documentation is resolved once
  the selection has rested 120 ms. A completion that times out (5 s) mutes the unprompted
  requests for 15 s.
- **Usages popup and tab** (`usages.rs`, panel tab `code-usages`). Cmd+click, F12 or
  Cmd+B (Ctrl+B off macOS) on a definition opens the symbol's usages in a scrollable popup
  beside the symbol, however many there are. Both the popup and the Usages tab exclude the
  declaration itself (`includeDeclaration: false`, plus dropping the symbol's own word on
  the fallback in case a server ignores the flag). If no usages remain, a small popup beside
  the symbol says `No usages of <symbol> found` (closed by Escape or clicking outside).
  While a definition or usages request takes longer than 180 ms, a compact loading popup
  (`Looking up <symbol>…` or `Finding usages of <symbol>…`) appears at the same anchor and
  is replaced by the result or dismissed on a jump, Escape, caret move, edit or drop.
  Non-empty usages popups have a heading with `Usages of <symbol>` and the count (`1 usage`,
  `7 usages`, or `100+ usages` while more remain), a top-right `"Open in Usages Tab"` icon
  button (when a references handler is installed) that closes the popup and moves the whole
  result into the Usages tab regardless of size, single-line rows in columns (the file's
  material icon, file name, right-aligned dimmed line number, and the line's text, showing
  the first 100 with a `"More usages…"` row that appends the next 100 in place without
  losing the scroll position), and a bottom footer showing the highlighted row's
  root-relative path as the highlight moves with mouse or keyboard. "Find Usages"
  (Shift+F12 and the context menu) still sends results of more than 6 places straight to
  the Usages tab and opens the same popup for up to 6. In the Usages tab results are
  grouped by file, line number and line text with the symbol marked, the symbol and counts
  in its header, Up / Down / Enter, and a close button; a row opens through
  `code_editor::open_location` and records a history jump.
- **Outline tab** (`outline.rs`, `code-outline`, always there). The focused file's
  `FileEditor::outline()` (Tree-sitter): follows `FocusedFileChanged`, marks the caret's
  innermost symbol, filters by substring keeping enclosing symbols, a row or Enter
  jumps. The header crumbs are the file pane's own; nothing is added to them.
- **Symbol search** (`symbol_search.rs`). Quick open's `@`: the focused file's symbols,
  then, once something is typed, those of the checkout's other files of the same
  language: a breadth-first walk skipping dot folders and vendored ones, at most 1,500
  files of 512 KiB and 700 ms. Prefix matches first, then inside the name, then letters
  in order.
  A mode registers `applies`: `@` applies only with a file of a language that has an
  outline in front, and never on quick open's Content tab; where it does not apply, or finds
  nothing, the whole query (the `@` included) ranks files as usual, so `@types` still finds
  the folder.
- **Chip** (`chip.rs`, `code-servers`). The servers of the checkout in front and of the
  file in front: hidden with none, quiet when ready (`2 servers`), busy while starting or
  indexing, a warning for a missing tool or a failed server. Its list has a row per
  server (name, root, state, open files, memory summed over the server's process group
  every 10 s) with Restart and Stop; a missing tool adds what was looked for and the
  install hint, a failed one its message, both copyable, and "Set its path…" opens the
  settings. "Look again" on either rebuilds the checkout's context from disk first.
  Running servers are registered with `code_shell::processes`.
- **Settings** (`settings.rs`, page `code-insight`). Per project: on or off, each
  verified language's server on or off, Rust's (off until listed under `languages`), an
  executable per server. Saving applies it: the project's documents are
  closed, its servers stopped, and what may be open is opened again. The idle minutes
  and the server cap are the app's; saving them writes them to every open project.
- **Lifecycle.** `CheckoutRemoved` and `ProjectClosed` close the checkout's documents
  with the manager and stop its servers; the editors stay.

Not there: no `@` search without a focused file; hover, completion and navigation in a
project with code insight off fall back to the editor's own; unused and deprecated code
is not drawn differently; the usages list is not updated when files change.

### Debug in the interface

`crates/socode-gpui/src/debug_ui/` draws the debugger of §5 and owns no debugger state
of its own: it reads `services().dap()` and `services().breakpoints()`, the instances the
agents' tools use, so either side sees what the other does.

| File | Holds |
| --- | --- |
| `breakpoints.rs` | the gutter column of debugged files, the breakpoint menu and form, persistence |
| `watches.rs` | per-project watch expression store (`debug-watches` code setting) |
| `sessions.rs` | `Debugger`: every top-level session of the manager, one model and dock tab each |
| `model.rs` | `Model`: one session and its subprocesses as the tab shows them, watch refresh, and what a stop does outside the tab |
| `tree.rs` | shared `VarTree` expansion, paging, depth bounds and row rendering |
| `tab.rs`, `columns.rs` | the dock tab: header controls, the three columns (including the Watch section) |
| `toolbar.rs` | the floating toolbar: the same controls over the window, drawn through `code_shell::overlays` |
| `evaluate_dialog.rs` | dedicated Evaluate Expression modal with multiline input and Tree / JSON / Raw views |
| `launch.rs` | the launcher behind `code_shell::launch::debug`, the notice when a start fails |
| `hover.rs`, `values.rs` | the hover wrapper, inline values, the expression under the mouse |
| `keys.rs` | key commands and quick open commands |

**Breakpoints.** A left press in the column toggles a line breakpoint; a right press
opens a menu with the condition, hit count and log message as a form (stored on Enter and
when the menu closes), Enable / Disable and Remove; on an empty row it sets one first. Marks
are drawn from the store on every change of it, at the adapter's verified line when it
moved one: enabled, disabled, conditional (any of the three texts), unverified (rejected).
When an edit moves marks, the editor's rows are written back to the store as one
replacement of the file's list, and the store's echo of that write is not drawn again, so
typing never fights the marks. Each project's breakpoints (its folder and its worktrees)
and the exception filters are saved 400 ms after a change as the project's code setting
`debug-breakpoints` (`BreakpointStore::to_json`) and loaded on `ProjectOpened`.

**Sessions.** `Debugger` follows `dap::Manager::subscribe()`. Each top-level session gets
a `Model` and a dock tab in the checkout its `cwd` is in; a session an agent started gets
its tab without the dock being raised. The same request started again (a restart, a second
run of the same program) takes the tab its ended run left. Closing the tab removes the
session from the manager and stops the debuggee's terminal.

**The tab.** Header: continue or pause, step over, into, out, restart, stop, and
Evaluate Expression (`Option+F8` on macOS, `Alt+F8` on Windows and Linux), enabled by
the selected session's state; while an agent is the driver they are off except Stop, and
"driven by <session title>" with **Take over** (`Session::take_over(Actor::User)`) is
shown. Body, three resizable columns, stacked when `DockPlacement::narrow()`: the stack
(processes when there are subprocesses, threads when there are several, frames; library
frames and files outside the checkout dimmed) over the project's breakpoints and the two
exception filters; the variables of the selected frame as a shared `VarTree` that stays
open across steps (kept by name path), cheap scopes open, a sequence with more than 100
indexed children listed 100 at a time behind "Show more", debugpy's helper buckets
(`special variables`, `function variables`, `class variables`, `protected variables`)
grouped under a collapsed **Protected Attributes** row after the real entries and its
`len()` row folded into the parent's type column (`dict: 2`, `list: 12`), copy, context
menus and (with `supportsSetVariable`) edit on hover, over the project's **Watch** section; and the
console with the adapter's output, evaluation in the selected frame (`Repl`) with
expandable structured results sharing `VarTree`, and its history on the arrow keys. Each
console line says what it is at its start: a bar beside the program's output (red for
stderr), `›` before an expression, `‹` before a flat value, which is coloured as the
editor's theme colours such a literal (number, string, `None`/`True`/`False`, an object
shown by its type), a cross before an error; the debugger's own messages are dim. Every
stop adds a rule with where the program stopped (a pause icon and `main.py:9`), so what
it printed between two steps reads apart; a stop with nothing in the console since the
last one moves that rule instead of adding another. The lists are `uniform_list`s over
rows the model rebuilds from the session's caches on each event; nothing waits on the UI
thread.

**Evaluate Expression dialog & Watch Expressions.** While paused, `Option+F8` / `Alt+F8`,
the toolbar button, or **Evaluate Expression…** in the code editor's right-click menu
(shown only while a debug session of the project is paused) opens the Evaluate Expression
modal, prefilling from the focused editor's selection, or from the expression under the
caret via `expression_at` when there is no selection, without evaluating on open, sharing
the session's expression history, and accepting multiline expressions (`Enter` inserts a
newline; `Cmd+Enter` / `Ctrl+Enter` evaluates verbatim). With no selection, every way of
opening the dialog (shortcut, toolbar button, editor menu) prefills the expression under
the caret. Structured results render in **Tree** (lazy DAP variable tree; the `dict: 2`
length on a collapsed debugpy row appears once its children have been loaded and is not
fetched just to show it), **JSON** (built on demand when opened, syntax-highlighted with
`editor_syntax`, offered only when the result is valid JSON or strictly plain DAP
containers via `dap::evaluation_to_json_at_epoch` without running extra expressions),
and **Raw** (unchanged adapter text) views with full-representation copying. Watch
expressions evaluate with `EvaluateContext::Watch` on breakpoint stops, steps, frame
switches, newly paused sessions, and when the user clicks **Refresh watches** (never
while running, and never automatically after a `Repl` evaluation or `set_variable`),
render structured results via `VarTree`, show errors inline on their row, and persist
expression strings only per project under `debug-watches`.

**The toolbar.** The same controls float over the window (`debug_ui/toolbar.rs`, through
`code_shell::overlays`) for the session the keys act on, while it lives and its project
is in front: centered under the title bar, and wherever the user drags it by its grip
for the rest of the run. The tab header's controls show only while that tab is the dock's
selected one; the toolbar stays with the debuggee's output tab in front or the dock
closed. Its elements' ids start with `debug-toolbar-` (`debug-toolbar-step-over`), the
header's with `debug-`.

**A stop.** The stopped line gets `LineStyle::Execution` with the arrow, a selected frame
that is another line `LineStyle::Frame`; the file opens at the stop with a history jump
and the tab is revealed. For a session an agent drives the keyboard is given back to where
it was, an open file is only scrolled, and nothing is revealed unless the session's project
is in front. An exception's text is shown across the top of the tab. The selected frame's
locals are written after the lines of its function that name them (from the `def` to the
stop; text only, values over 48 characters cut). `SystemExit` under the uncaught filter is
continued automatically unless "raised" is on or an agent drives. The agent's rail row
says "debugging" or "paused at file:line" until the session ends or is taken over.

**The debuggee's terminal.** `SessionEvent::RunInTerminal` starts `request.spawn` with
`code_shell::dock::run` and answers `started(pid)` or `failed(reason)`. The program writes
to that terminal, not to the adapter (debugpy's `redirectOutput` is off with
`integratedTerminal`), so the model copies the run's `RunEvent::Output` into the console as
stdout lines: the output reads beside the stack and the variables, and the terminal tab is
only needed to type into the program.

**Hover.** Registered after code insight, the provider wraps the one in `Providers.hover`:
in the file of the selected frame of a paused session the name under the mouse, with its
owners (`self.items`), is evaluated (`EvaluateContext::Hover`) and shown above the wrapped
provider's text; anywhere else the wrapped provider answers alone.

**Keys.** F5 continue / pause, F10 step over, F11 step into, Shift+F11 step out, Shift+F5
stop, Cmd/Ctrl+Shift+F5 restart, Option+F8 / Alt+F8 Evaluate Expression, bound everywhere
and passed on when no session takes them; F9 toggles a breakpoint at the caret in a file
editor. Quick open: `Debug: <file>` for the focused debugged file, the controls that
apply, Evaluate Expression, Take Over, Remove All Breakpoints.

**Not there.** A selected expression is not evaluated on hover (the hover seam carries
no selection); data and function breakpoints; attach to a process from the interface; F5
does not start a session; the step buttons reuse existing icons.

## 7. Agents (MCP)

**Shared services.** `code::services` is the one home of the instances the panes and the
tools share. `services() -> &'static Services` (made on first use, any thread) gives
`lsp() -> &lsp::Manager`, `dap() -> &dap::Manager`, `breakpoints() -> &BreakpointStore` and
`runs() -> &run::Registry` (the same registry as `run::registry()`). `shutdown()` stops debug
sessions, language servers and headless runs; the app calls it at quit.

`Services::context(path) -> CodeContext { checkout, project, setup, runs }` says where an
absolute file or folder belongs and what its project has: the `TerminalSetup` and the
`ProjectRuns`. `CodeContext::toolchain()`, `.document()` (an `lsp::DocumentContext`) and
`.run_context()` build what the cores take. The answer comes from a resolver the app
registers with `set_resolver`; it is called on any thread, the interface's included, so it
must not wait. Without one, or for a path it does not know, `locate(path)` decides by the
disk: the checkout is the nearest folder with `.git`, the project that checkout or, for a
linked git worktree, the repository it was added to; the setup and runs are the defaults.

`socode-gpui/src/code_agent.rs` is the app's resolver. `install(&shell, cx)` (one line in
`main.rs`) keeps a copy of the workspace's project list, terminal setups and run
configurations behind a lock, refreshed whenever the shell notifies and something in them
changed, and answers from the copy: the innermost project folder holding the path, else
the project whose linked worktree the path is in. A project that is a folder inside a
larger repository is its own checkout. It also applies the setting below and registers
`shutdown` for quit.

**The server.** `code::bridge`, built like `db_bridge.rs`: a listener on `127.0.0.1`,
a random token per agent session, and the stdio subcommand `code-mcp` of the SOCode
binary, which each provider is handed when a session starts (Claude `--mcp-config`, Codex
`mcp_servers.socode_code.*`, ACP `mcpServers`) and which forwards every `tools/call` as
one JSON line `{session, token, tool, arguments}`. Server name `socode_code`. A call
needs no interface thread: it is answered on its connection's thread and
may wait there for a program (at most 300 s; the stdio side waits a minute longer).

**Capability.** `bridge::environment(session, cwd, project, executable)` is called by
`runtime.rs` for a local session that is not text-only. The token maps to the session id,
the folder the agent runs in and its project. Every path a tool is given is made absolute
(relative ones from the session's folder), has `..` and symbolic links resolved, and must
lie inside the session's folder, its project or its checkout; anything else is refused.
Runs and debug sessions of other projects do not exist as far as the tools can tell. No
answer is longer than 30,000 bytes. Settings › Providers › "Code tools for agents"
(`Preferences::code_agents`, on by default) turns the capability off for sessions started
afterwards.

**Tools.** Answers are plain text; paths are shown from the checkout; lines and columns
count from 1.

| Tool | Does | Asks first (Claude) |
|---|---|---|
| `code_servers_start` | Starts the language servers for a file's project and waits until they are ready, or reports the missing tool with its install hint; they stay up (a lease of 15 minutes from the agent's last use, renewed by each insight call) | yes |
| `code_diagnostics` | Errors and warnings for up to 20 files once the running servers have settled (20 s default); columns are characters from 1 | no |
| `code_definition` | Definition of the symbol at `file` + `line` + `column` (in characters), or + `symbol` (a name on that line): path, line, column, the line's text | no |
| `code_references` | Every use, the same way; at most 120 listed | no |
| `code_hover` | Type, signature and documentation | no |
| `code_symbols` | A file's outline with line ranges | no |
| `run_list` | The project's configurations and the built-in tasks for a file or test, each as the command it becomes in this checkout | no |
| `run_start` | A configuration or task by `name`, or a `command` line (+ `cwd`, `env`); `StartedBy::Agent`; in a dock tab, or headless with `wait_s`, which waits for the exit code and output | yes |
| `run_output` | Output and state, incrementally with a `cursor` | no |
| `run_stop` | Stops a run this session started | no |
| `run_status` | Running and recently ended runs of the checkout, the user's included, with local addresses | no |
| `debug_start` | `run_start`'s targets under debugpy (`internalConsole`), `breakpoints` set first; returns at the first stop or the end | yes |
| `debug_breakpoints` | `list` / `set` / `clear` plain line breakpoints by file and line; the editor's store. A condition, hit condition or log message is refused here | no |
| `debug_breakpoint_condition` | A breakpoint with a `condition`, `hit_condition` or `log_message`: the debuggee evaluates them, so it is like `debug_evaluate` | yes |
| `debug_continue`, `debug_step` | Continue (or keep waiting), step `over` / `in` / `out`; return the next stop or the end | no |
| `debug_stack` | Frames with ids and the locals of the top 1 to 5 | no |
| `debug_variables` | The children of one `ref`, paged | no |
| `debug_evaluate` | An expression in a frame (it can change the program) | yes |
| `debug_stop`, `debug_sessions` | End a session; list the project's sessions | no |

A stop is reported as the reason, file and line, three source lines either side, up to 12
frames, the top frame's locals (40 at most, each value cut at 240 bytes, `ref=N` where it
can be expanded) and what the program printed since the last report. An end is the exit
code and that output. A wait that runs out says the program is still running and changes
nothing.

**Calls and connections.** The stdio server answers `tools/call` on a thread per call
(at most 16 at once), so `debug_stop` is not held up behind a `debug_continue` that waits, and
`notifications/cancelled` closes that call's connection to the app: the call gets no answer,
and the app, noticing the hang-up, ends its wait (the program or run it waited for is left
as it is). A tool that panics answers with an error and frees its connection slot (a drop
guard); a request must be complete within 10 s whatever the pace it arrives at. The accept
loop logs and backs off on an error and carries on; the cached hub listens again, on the
same address if it can, with the sessions already issued, if its thread ever ends.
`bridge::revoke(session)` ends a session's token (nothing in the app calls it yet), and at most 512 sessions are remembered. A session needs an
absolute folder and project to be given a capability, and a checkout that the app does not
vouch for and that lies above both is replaced by the session's own folder.
"Unseen output" of a debug session is counted per agent session in all the bytes the
session ever printed.

**Who steers.** Sessions an agent starts have `Actor::Agent(session id)` as origin and
driver. `debug_continue`, `debug_step`, `debug_evaluate` and `debug_stop` check
`Session::driver()` and refuse, saying so, once the user has taken the session over;
`debug_stack`, `debug_variables` and `debug_sessions` keep working. A run is stopped only
by whoever started it.

**Language servers are started only on request.** A language server is a program from the
project's own environment, so a pre-allowed tool must not start one (an agent allowed to edit
but not to run commands could plant `.venv/bin/basedpyright-langserver`). The `code_*` insight
tools join only servers that already run (the editor's, or those `code_servers_start`
started: `lsp::Manager::with_running_file`) and otherwise answer that no server is running
and which tool to call. The question is put in the text the manager holds for the file,
which is the editor's when it has the file open with unsaved changes. Servers started for an
agent carry a lease of 15 minutes (`Manager::start_servers`, renewed by that agent's
later calls) that the idle sweep respects.

**Trust.** Program output, variable values, evaluation results and hover text are the
project's own text and can be written to steer an agent. They are returned under a line
saying they are data, and the server's instructions and each such tool's description say
the same. Claude is given the reading and steering tools ahead of its permission mode
(`bridge::claude_allowed_tools()`); `run_start`, `debug_start`, `debug_evaluate` and `debug_breakpoint_condition` run the
project's code and go through the session's permission mode like a shell command.

**Not there.** Completion and signature help (an editor's needs), attach to a process,
exception filters, and remembering what an agent ran as the project's last
run. A file the editor shows under another spelling of its path than the resolved one is
opened a second time by a tool rather than joined.

## 8. Verification

**Run in the interface.** `cargo test … -p socode-gpui run_ui -- --test-threads=1`: ten
GPUI tests in `run_ui/tests.rs` on a real shell and a temporary project whose `.venv` holds
a stand-in interpreter: a file task run with unsaved edits (saved first; tab, registry
entry, output, exit code, last run, reuse of the tab on rerun); an unresolvable
configuration's sentence; a stop through the registry and a restart while running; the
gutter's marks, a real click on one and the `Spawn` it starts, its menu with and without a
debugger; the header's buttons, menu inside and outside a package, default and key; the
settings page into `Workspace::project_runs` and back through a restore; the chip with an
agent's headless run, its output tab, stop, rerun and removal; the quick open commands; an
agent's run in a tab. With `SOCODE_TEST_PYTHON`, one test runs real pytest from a marker
(a passing and a failing test, exit codes 0 and 1, pytest's output). Nothing was looked at
in the running app: the page's and the output tab's layout, the right-click menu on a
marker and opening a detected address in the browser are untested beyond compiling.

### The self-test in a real window

The statements above that nothing was looked at in the running app are about the
tests; the self-test below did look. `scripts/code-selftest/run.py` starts the development
build (built with `--features selftest`) against a sample Python project and a throwaway
data directory under `/private/tmp/code-selftest`, and the app drives itself through the
window's own event path (`shell/code_selftest.rs`, `window.dispatch_event` with real
mouse and key events; clicks go to where `debug_selector` says the element was drawn).
It never touches the user's data or the installed app, and ends every process it
started (it lists them by the sample project's path, so it leaves other work alone).

- The code exists only with the cargo feature `selftest` of `socode-gpui` (off by
  default: the ordinary and release builds compile none of it and gain no dependency).
  The feature turns on GPUI's `test-support` for `Window::debug_bounds` (a SOCode
  addition to the vendored GPUI, listed in `NOTICE`) and `Window::render_to_image`.
  The probes (`code_insight/probe.rs`, `run_ui/probe.rs`, `debug_ui/probe.rs`) are
  read-only accessors it uses to observe each feature.
- Pictures are the frame drawn again off screen (`render_to_image`): no screen recording
  permission, and they work behind a locked screen. They show no backdrop blur, so a
  popover looks a little more see-through than on screen. They are saved to
  `/tmp/code-selftest/shots/`.
- Steps, each writing pass or fail with its details to `result.json` (`report.json` for the
  agent and shutdown steps): 0 the project opens with a session; 1 servers go from
  starting to ready; 2 the type error and the unused import on their lines and in the
  header count; 3 member completion, accepting one, signature help; 4 hover, Cmd-click and F12 to
  another module, Back; 5 find usages and opening one; 6 the Outline tab and `@` symbol
  search; 7 Run from the header and rerun, a failing test from its gutter marker; 8 a
  configuration made through the settings page's model, in the header menu and quick open;
  9 a breakpoint set by a gutter click, Debug from the header's menu, stop with the arrow,
  stack, locals, console evaluation, step over with the floating toolbar while the
  debuggee's output tab is in front, continue to exit 0, the toolbar gone, the debuggee's
  output in its tab and in the console, decorations cleared; 10 a single test debugged from the marker's menu; 11
  the agents' tools through `socode-gpui code-mcp` with a session's environment
  (diagnostics, definition, run with wait, debug to a breakpoint, variables, step,
  continue), the app showing the agent's stopped session and rail status, Take over by a
  click and the tool refusing; 12 shutdown: the app quitting by itself, ended by SIGTERM
  in the middle of a debug session, and by SIGKILL (nothing survived either way); 13 idle
  time one minute, closing the file panes stops both servers (about a minute); 14 a
  project whose environment has no debugpy shows the install command.
- Run it: `cargo build --manifest-path crates/socode-gpui/Cargo.toml -p socode-gpui
  --profile native-dev --features selftest`, then `python3 scripts/code-selftest/run.py`
  (all steps, about six minutes) or `--only insight,run,debug,idle,nodebugpy,agent,sigkill`.
  It needs `~/Dev/socode-ide-fixture/.venv` (basedpyright, ruff, debugpy, pytest) and `uv`.
- Found and fixed by it: Debug or Run chosen in a gutter marker's menu aborted the app;
  Escape did not close a project's dialog while a field had focus; the runs chip hid
  finished runs; hover popovers cut the end of a type; the marker's tip covered its own
  menu; the debugpy hint was wrong for an environment made by `uv venv`.
- Found by looking at its pictures and fixed: the completion documentation box covered the
  list in a narrow pane (it is placed beside the list, else above or below, never over the
  list or the caret's line, and left out without room; `code_editor/popup_place.rs`, both a
  narrow and a wide picture are taken); the Run configurations page was taller than the
  window with its Save under the fold (project settings pages now sit in
  `code_shell::settings::page_frame`: the body scrolls, the footer with Save stays); the
  debug console showed debugpy's "Server[1] disconnected unexpectedly" as an error (it is the
  error answer to a thread refresh made as the program goes away, not stderr; a refresh that
  fails while the program is not paused is dropped, as is adapter stderr after the exit); a
  restarted or newly started session of the same program shared the old console (a restart
  keeps it under a ruled "Restarted" line, any other start begins empty); the Run and Debug
  buttons did not say what they start (their tooltips name the target, the menu ticks it);
  a marker's tip stayed under its own menu.
- Left as it is, by design or too large for one night: the header's Run and Debug buttons
  start the project's last run, so after running a user configuration they start that
  configuration, whatever file is open (the tooltip says which; the menu chooses); the run
  tab's header has no "Open in browser" (the dock's header seam has no controls for a run
  tab; the chip list has it); a Usages row longer than the right panel is cut at its edge
  without an ellipsis; inline values at a stop are cut at the pane's edge; the editor's
  soft wrap can split `->` between its two characters; section labels of the Code insight
  page sit a little right of the checkboxes under them.

### Code insight

Nothing here was looked at in the running app; all of it is GPUI tests (state, and
headless paints where noted).

- `code_insight/tests.rs`, a file pane over scripted servers (`lsp::fake`): diagnostics
  of two servers land under their own source on the right bytes of a text with
  non-ASCII characters, follow typing before any server hears of it, a late report on
  the old text is not shown, and closing the pane closes the document and clears them;
  completion narrowed and ordered, documentation resolved on selection, the list kept
  while one more letter is typed, the import applied with the item; hover and
  signature help; two usages stay in the editor's list, eight open the Usages tab (which
  paints), and a row is a jump Back returns from.
- `code_insight/shell_tests.rs`, a whole shell: go to definition into another file the
  server names by its resolved path opens it in a pane under the editors' spelling and
  is served by the same server, Back returns, usages reveal the tab in the right panel
  and a row opens its file; the Outline follows the pane in front, marks the caret's
  symbol, filters, jumps and paints, and `@` lists the file's and the checkout's
  symbols; the chip is hidden, quiet, busy, warns for a missing tool (hint copied) and
  for a failed start; the settings page sets a path, disables the project (no document
  open, no server, none started later), enables it again; removing the project closes
  its documents and stops its servers.
- With `SOCODE_TEST_PYTHON`: the real basedpyright through the real manager marks a
  type error in a pane, its processes are listed as running work and measured, and
  go to definition opens the other file at the definition.
- Core: `code::lsp::manager_tests` cover the per-server versions, the project settings
  and limits, and the virtual environment's libraries.

**Debug in the interface.** By test only; the app was not launched. `debug_ui/tests.rs`
drives a real shell and real file editors against the core's scripted adapter
(`dap::fake`, behind the core's `test-support` feature, through
`Manager::start_scripted`): a gutter press toggling the store and the marks, an agent's
breakpoint appearing, edits above moving breakpoints, the right-press menu and its form,
the per-project save and reload; a session from its first stop to its end (tab, title,
arrow on the stopped row, file opened, stack with dimmed library frames, variables, a
paged list, inline values, console evaluation, set variable, hover while paused and
after, a step, a selected frame, F5 to the end, marks cleared); the `runInTerminal`
request answered with the pid of a real dock run and that run stopped by closing the tab;
an agent's session (tab not raised, rail status, controls off, Take over); the
`SystemExit` rule both ways; the notice for a program no debugger takes.
`debug_ui/real_tests.rs`, with `SOCODE_TEST_PYTHON`, starts a script through
`code_shell::launch::debug` under the real debugpy with its debuggee in a dock terminal:
breakpoint, locals, step, restart in the same tab, run to exit code 0. With
`SOCODE_TEST_GO_BIN` and `SOCODE_TEST_JS_DEBUG` the same file does it for a Go
program under Delve (output in the console) and a Node program under js-debug (in a
dock terminal, stopped in the child session): breakpoint, the stop's mark, locals, a
step, run to the end. What tests cannot
show is how the tab looks: column proportions, colours, the icons chosen for the step
buttons and the drag of the dividers were never seen.

### Go, Node.js, TypeScript and Vue

Run against the real tools (gopls 0.24, Delve 1.27, vtsls 0.3, @vue/language-server 3.4,
js-debug 1.140, Node 26, Go 1.27), each test passing trivially without its variable:

- `lsp/real_other_tests.rs`: gopls and the TypeScript server on a small module and package (diagnostics,
  definition, references, hover, completion), and a Vue component whose script is answered
  through the TypeScript server and whose template by the Vue server.
- `dap/real_other_tests.rs`: a Go program built, stopped, inspected, stepped and run to
  exit code 4; a Go test stopped inside `TestDouble` with the other test not run; a build
  error said in the compiler's words; a Node program stopped in its child session,
  stepped and run to its end; `node --test` stopped inside one test; TypeScript run by
  `npx tsx` stopped on its own line through the source map; the adapter process gone
  when the program ends.
- `bridge/real_other_tests.rs`: `debug_start`, `debug_evaluate`, `debug_step`,
  `debug_continue` and `debug_stop` over the bridge's wire for `go run .` and
  `node app.js`, a conditional breakpoint in each.
- `debug_ui/real_tests.rs`: both through the app's launcher (above).

Not verified, or not there: the run markers and the Run and Debug rows of these
languages were not looked at in the running app; Jest and Mocha commands are built by
rule and were never run (Vitest and `node --test` shapes neither, beyond `node --test`
under the debugger); a Vue application is not debugged (that is the browser's
debugger, not Node's); a Go program under the debugger has no terminal and no input;
js-debug gives no exit code; files an agent changes on disk reach gopls and the
TypeScript server only once they are opened or saved in the editor, since no server is
sent `workspace/didChangeWatchedFiles`; Rust stays as it was.

### Language tools

`code::tools` knows the tools the features above use, in four groups: Python
(basedpyright, ruff, debugpy, pytest), Go (gopls, Delve), TypeScript, JavaScript and
Vue (vtsls, the Vue language server, js-debug) and Rust (rust-analyzer). Rust's base is
`rustup` and its install is `rustup component add rust-analyzer`, run in the checkout so
a `rust-toolchain.toml` names the toolchain. A `rust-analyzer` on the path that is
rustup's proxy counts only when `rustup which rust-analyzer` finds the component behind
it. rust-analyzer is never asked for by the missing-tools card, since Rust's server
runs only for a project that switched it on under Code insight; Rust has no debug
adapter here. Not verified: `rustup component add` was never run from the page. `survey(&Toolchain, folder)` says for
each where it was found, looking the way the feature that uses it looks (the registry's
`resolve` for a server, one run of the interpreter for what it can import, `go_tool`,
`dap::find_js_debug`), and each group's base: `Ready` (the virtual environment's
interpreter, `go`, `npm`), `NoEnvironment` (a Python that is not the checkout's) or
`Missing`. `install(&[&Tool], &Toolchain)` gives the runs that install them, one per
installer: `<python> -m pip install …` into the checkout's environment (`uv pip install
--python <python> …` when the environment has no pip), `go install …@latest`,
`npm install -g …`, and for js-debug a script that asks GitHub for the latest release's
`js-debug-dap-*.tar.gz` and unpacks it in `~/.local/share`. Nothing is installed into a
Python outside the project: without a virtual environment `install` refuses and
`create_environment` gives the run that makes `.venv` (`uv venv --seed .venv` where uv
is installed, else `python3 -m venv .venv`).

The page (`code_insight/tools_page.rs`, page `code-tools`, "Language tools") is for the
checkout in front, since an environment and a `node_modules` belong to a checkout. It
lists each group with its base, each tool with where it was found or an Install button,
"Install the N missing" per group, "Create .venv", and "Check again". An install is
started with `run_ui::start_for_plugin` under the dock group "Tools"; the page follows
the run in the registry, says which one failed, looks again and has code insight reopen
the project's files, so a server that just arrived starts without a restart.

A row keeps its status ("Installed", an Install button) at full width on the right and
lets the text beside it give way: the name, what it is needed for, and where it was
found as a truncated line of its own.

When a project opens (and for the ones open when the app starts), a watcher in the same
file looks at it once per run of the app: `tools::needed(languages)` gives the tools of
the languages the project is written in (see "A project's languages" below), and
`tools::missing` keeps those that `survey` did not find. A test runner is never asked for. What is missing is said in a card of
the notification stack (`notifications/tools_notice.rs`), one line per language, with
"Show" (opens this page) and "Don't show again". The latter saves `{"quiet": true}` as
the page's value for the project, and the watcher skips a quiet project; the page's
checkbox "Tell me when this project's tools are missing" turns it back on. After an
install the card is corrected or taken away, never raised anew.

Verified: `code::tools` tests (lookup, the commands word for word, the refusals) and
`run_ui/tests/tools.rs` on a real shell: the page opened from the project dialog, its
groups and rows, the refusal without an environment and, with `SOCODE_TEST_INSTALL`
(it downloads), `.venv` made and ruff installed into it and found; the card for a
project with Python files and no tools, "Show" opening the page, and "Don't show again"
saved and kept to on the next open. Not verified: the
Go, npm and js-debug installs were never run (their commands are only compared as
text) and `npm install -g` fails where the global folder needs root. The card and the
page were looked at in a real window by the self-test's step 15 (`run.py --only tools`,
not in the default run; pictures `tools-notice` and `tools-page`).

### A project's languages

`code::languages` is the one place that reads what a project is written in:
`detect(folder)` gives a set of `ProjectLanguage` (Python, Go, Node, Vue, Rust) from the
folder and the folders right inside it (the files that name a Python project or `.py`
files, `go.mod`, `Cargo.toml`, `package.json`, Vue among that package's dependencies),
and `at(folder)` the same for one folder. A project is a set of languages, not one, and
detection errs both ways (one helper script makes a Rust project "Python"), so a project
corrects it: `Languages::with(&Choices)` applies what it said, by language id (`true`
counts whatever the folder shows, `false` never does). The choices are kept under the
key `languages` beside the pages' values (`code_shell/languages.rs`: `of(project, cx)`
is detection as corrected, `choose` saves a choice and forgets one that says what the
folder says anyway; a look at a folder is trusted for 20 seconds).

Three things follow it. `SettingsPage::languages` names the languages a page is for,
and the project menu lists a page only in a project written in one of them
(`settings::pages_for`; empty means every project). The "Language tools" page shows
the groups of the project's languages only, under "Languages of this project" with one
checkbox per group, which is where a project corrects the detection. And the card about
missing tools asks for the tools of those languages. The Projects step of onboarding
takes its language icons from `languages::at`.

### Python environments

`code::environments` is the one definition of a virtual environment. `is_environment`
is true for a folder with a `pyvenv.cfg` (what `python -m venv`, uv and virtualenv
write) or, for an older virtualenv, an `activate` script; the terminal setup's
`find_venv`, the toolchain and the project scan all ask it. `read` gives what the
`pyvenv.cfg` says (version, the Python it was made from, whether uv made it) without
running the interpreter, and `find(folder, project)` lists a checkout's environments:
the folders right inside it and inside those, under any name, and for a worktree the
ones at the top of the project. `create` gives the run that makes one (`uv venv --seed
[--python X] NAME`, where uv finds or downloads the Python; without uv `<python> -m venv
NAME` from a version or path on the PATH of the project's terminals), `install` the run
that fills one from the checkout's dependency files (`sources`: `requirements*.txt` at
the top, `requirements/*.txt`, and `pyproject.toml` as `-e .`; pip, or `uv pip install
--python` for an environment without pip), and `remove` deletes one, only if it is an
environment inside the checkout or the project (a link is removed, never its target).

Which environment is in use is not stored a second time: it is the project's terminal
setup (`TerminalSetup::venv`), which terminals, agents and the toolchain already read.

The dialog (`code_insight/environments_page.rs`, page `python-environments`, listed for
Python projects only) is for the checkout in front. It lists the environments with
their version and origin and marks the one in use; "Use" writes the environment into
the terminal setup as a path relative to the checkout (`Shell::set_project_venv`), and
"Activate in terminals" does the same for an environment the code features found by
themselves while the setup has virtual environments off. "Recreate" (same folder, same
Python version) and "Delete" ask first in the row. "New environment" takes a folder
(`.venv` when empty) and a Python (a version, a path, or nothing), with the versions
found on the PATH as buttons; the first environment of a checkout is put in use.
"Dependencies" ticks the files a new environment is filled from, and installs them into
the one in use. Everything runs in a terminal tab of the dock group "Tools", and after
each change code insight restarts the project's servers with the interpreter they now
have. Deleting the environment the setup names sets the setup back to Automatic.

Verified: `code::languages` and `code::environments` tests (detection and corrections;
`pyvenv.cfg` of venv, uv and an old virtualenv; the list for a project and a worktree;
the commands word for word; the refusals of `remove`), and on a real shell
`run_ui/tests/environments.rs` (the page listed for a Python project and not for a Rust
one; Use, a refused name, an environment made and filled through a stand-in `uv` in
dock tabs, Delete resetting the setup) and `run_ui/tests/tools.rs` (the groups shown
follow the project's languages and its choices). Not verified: a real `uv venv` or
`python -m venv` started from the dialog, a real dependency install and Recreate. The
dialog and a row's Delete question were looked at in a real window by the self-test's
step 15a (`run.py --only tools`; pictures `python-environments` and
`python-environments-confirm`). Not there: environments outside the project (conda,
pyenv, Poetry's cache) are not listed at all.
