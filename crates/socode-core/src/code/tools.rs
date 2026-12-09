//! The tools the code features need, for one checkout: which are there,
//! which are missing, and the command that installs each. Finding a tool
//! here is finding it the way the feature that uses it does, so a tool
//! this calls installed is one that will run.
//!
//! Nothing is installed from here: `install` gives a run configuration, and
//! the caller starts it where the user sees it, when the user asks.
use super::dap::find_js_debug;
use super::languages::{Languages, ProjectLanguage};
use super::lsp::Registry;
use super::run::{literal, RunConfig, BUILTIN_PREFIX};
use super::toolchain::Toolchain;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    Python,
    Go,
    Node,
    Rust,
}

impl Group {
    pub const ALL: [Group; 4] = [Group::Python, Group::Go, Group::Node, Group::Rust];

    pub fn title(self) -> &'static str {
        match self {
            Group::Python => "Python",
            Group::Go => "Go",
            Group::Node => "TypeScript, JavaScript and Vue",
            Group::Rust => "Rust",
        }
    }
}

/// How a tool gets onto the machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Installer {
    /// A package for the checkout's virtual environment.
    Pip(&'static str),
    /// A program `go install` builds.
    Go(&'static str),
    /// Packages installed for the user with `npm install -g`.
    Npm(&'static [&'static str]),
    /// js-debug's release archive, unpacked in `~/.local/share`.
    JsDebug,
    /// A component of the checkout's Rust toolchain, added with rustup.
    Rustup(&'static str),
}

/// How a tool is looked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Finder {
    /// A language server of the registry, by its id.
    Server(&'static str),
    /// A module the checkout's interpreter can import.
    Module(&'static str),
    GoProgram(&'static str),
    JsDebug,
    /// A language server that rustup may stand in for: its proxy is on the
    /// path whether or not the component behind it is installed.
    RustupServer(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tool {
    /// Stable: names the tool to `install`.
    pub id: &'static str,
    pub name: &'static str,
    pub group: Group,
    /// What works with it, to finish "Needed for ...".
    pub purpose: &'static str,
    finder: Finder,
    installer: Installer,
}

pub const TOOLS: &[Tool] = &[
    Tool {
        id: "basedpyright",
        name: "basedpyright",
        group: Group::Python,
        purpose: "completion, navigation and type errors",
        finder: Finder::Server("basedpyright"),
        installer: Installer::Pip("basedpyright"),
    },
    Tool {
        id: "ruff",
        name: "ruff",
        group: Group::Python,
        purpose: "lint warnings",
        finder: Finder::Server("ruff"),
        installer: Installer::Pip("ruff"),
    },
    Tool {
        id: "debugpy",
        name: "debugpy",
        group: Group::Python,
        purpose: "debugging",
        finder: Finder::Module("debugpy"),
        installer: Installer::Pip("debugpy"),
    },
    Tool {
        id: "pytest",
        name: "pytest",
        group: Group::Python,
        purpose: "running tests from the editor",
        finder: Finder::Module("pytest"),
        installer: Installer::Pip("pytest"),
    },
    Tool {
        id: "gopls",
        name: "gopls",
        group: Group::Go,
        purpose: "completion, navigation and errors",
        finder: Finder::Server("gopls"),
        installer: Installer::Go("golang.org/x/tools/gopls@latest"),
    },
    Tool {
        id: "dlv",
        name: "Delve (dlv)",
        group: Group::Go,
        purpose: "debugging",
        finder: Finder::GoProgram("dlv"),
        installer: Installer::Go("github.com/go-delve/delve/cmd/dlv@latest"),
    },
    Tool {
        id: "typescript",
        name: "vtsls",
        group: Group::Node,
        purpose: "completion, navigation and errors in TypeScript and JavaScript",
        finder: Finder::Server("typescript"),
        installer: Installer::Npm(&["@vtsls/language-server"]),
    },
    Tool {
        id: "vue",
        name: "Vue language server",
        group: Group::Node,
        purpose: "Vue components (with vtsls)",
        finder: Finder::Server("vue"),
        installer: Installer::Npm(&["@vue/language-server", "typescript"]),
    },
    Tool {
        id: "js-debug",
        name: "js-debug",
        group: Group::Node,
        purpose: "debugging Node.js programs",
        finder: Finder::JsDebug,
        installer: Installer::JsDebug,
    },
    Tool {
        id: "rust-analyzer",
        name: "rust-analyzer",
        group: Group::Rust,
        purpose: "completion, navigation and errors, once Rust is switched on under Code insight",
        finder: Finder::RustupServer("rust-analyzer"),
        installer: Installer::Rustup("rust-analyzer"),
    },
];

impl Group {
    /// The language a project is written in when it has a use for the group.
    pub fn language(self) -> ProjectLanguage {
        match self {
            Group::Python => ProjectLanguage::Python,
            Group::Go => ProjectLanguage::Go,
            Group::Node => ProjectLanguage::Node,
            Group::Rust => ProjectLanguage::Rust,
        }
    }
}

/// The tools a project written in `languages` has a use for
/// (`languages::detect`, as the project corrected it). A test runner is
/// left out, since which one a project uses is its choice, and so is
/// rust-analyzer, which runs only for a project that switched Rust on.
pub fn needed(languages: Languages) -> Vec<&'static Tool> {
    (TOOLS.iter())
        .filter(|tool| match (tool.group, tool.id) {
            (_, "pytest" | "rust-analyzer") => false,
            (Group::Node, "vue") => languages.contains(ProjectLanguage::Vue),
            (group, _) => languages.contains(group.language()),
        })
        .collect()
}

/// The tools a project in `folder`, written in `languages`, has a use for
/// and does not have. As `survey`, not for the interface thread.
pub fn missing(toolchain: &Toolchain, folder: &Path, languages: Languages) -> Vec<&'static Tool> {
    let needed = needed(languages);
    if needed.is_empty() {
        return Vec::new();
    }
    (survey(toolchain, folder).iter())
        .flat_map(|group| group.missing())
        .filter(|tool| needed.contains(tool))
        .collect()
}

pub fn tool(id: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|tool| tool.id == id)
}

/// What a group's tools are installed with, and whether it is there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Base {
    /// There: the interpreter of the virtual environment, `go`, `npm`.
    Ready(PathBuf),
    /// A Python without a virtual environment of the checkout. Tools on the
    /// path are still found, but nothing is installed into it: that Python
    /// is the system's or another project's.
    NoEnvironment(PathBuf),
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolState {
    pub tool: &'static Tool,
    /// Where it was found.
    pub found: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupState {
    pub group: Group,
    pub base: Base,
    pub tools: Vec<ToolState>,
}

impl GroupState {
    pub fn missing(&self) -> Vec<&'static Tool> {
        (self.tools.iter())
            .filter(|state| state.found.is_none())
            .map(|state| state.tool)
            .collect()
    }
}

/// What the interpreter says it can import, of `modules`.
pub(super) fn importable(python: &Path, toolchain: &Toolchain, modules: &[&str]) -> Vec<String> {
    let script = "import importlib.util, sys\n\
                  for name in sys.argv[1:]:\n    \
                  print(name if importlib.util.find_spec(name) else '')";
    let mut probe = Command::new(python);
    probe.arg("-c").arg(script).args(modules).envs(
        toolchain
            .environment
            .iter()
            .map(|(key, value)| (key, value)),
    );
    crate::process::configure_child(&mut probe);
    match crate::process::output(&mut probe) {
        Ok(output) => String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// `program` when it is the tool itself. When it is rustup standing in
/// for it, the program rustup would run for a checkout in `folder`, and
/// `None` when the toolchain there lacks the component.
fn behind_rustup(
    program: PathBuf,
    name: &str,
    toolchain: &Toolchain,
    folder: &Path,
) -> Option<PathBuf> {
    let proxy = std::fs::canonicalize(&program)
        .ok()
        .and_then(|target| Some(target.file_stem()?.to_string_lossy() == "rustup"))
        .unwrap_or(false);
    if !proxy {
        return Some(program);
    }
    let mut ask = Command::new(toolchain.tool(None, "rustup")?);
    ask.args(["which", name]).current_dir(folder).envs(
        toolchain
            .environment
            .iter()
            .map(|(key, value)| (key, value)),
    );
    crate::process::configure_child(&mut ask);
    let output = crate::process::output(&mut ask).ok()?;
    let found = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    (output.status.success() && found.is_file()).then_some(found)
}

fn base(group: Group, toolchain: &Toolchain) -> Base {
    match group {
        Group::Python => match (toolchain.python(), &toolchain.venv) {
            (Some(python), Some(_)) => Base::Ready(python),
            (Some(python), None) => Base::NoEnvironment(python),
            (None, _) => Base::Missing,
        },
        Group::Go => toolchain
            .tool(None, "go")
            .map_or(Base::Missing, Base::Ready),
        Group::Node => toolchain
            .tool(None, "npm")
            .map_or(Base::Missing, Base::Ready),
        Group::Rust => toolchain
            .tool(None, "rustup")
            .map_or(Base::Missing, Base::Ready),
    }
}

/// The state of every tool for a checkout at `folder`. Runs the
/// interpreter once and reads the disk: not for the interface thread.
pub fn survey(toolchain: &Toolchain, folder: &Path) -> Vec<GroupState> {
    let registry = Registry::builtin();
    let python = toolchain.python();
    let modules: Vec<&str> = (TOOLS.iter())
        .filter_map(|tool| match tool.finder {
            Finder::Module(module) => Some(module),
            _ => None,
        })
        .collect();
    let imported = match &python {
        Some(python) => importable(python, toolchain, &modules),
        None => Vec::new(),
    };
    let find = |tool: &Tool| match tool.finder {
        Finder::Server(id) => registry
            .server(id)
            .and_then(|spec| spec.resolve(toolchain, None, folder))
            .map(|(program, _)| program),
        // Found is said with the interpreter that has it.
        Finder::Module(module) => (imported.iter().any(|name| name == module))
            .then(|| python.clone())
            .flatten(),
        Finder::GoProgram(name) => toolchain.go_tool(name),
        Finder::JsDebug => find_js_debug(toolchain),
        Finder::RustupServer(id) => registry
            .server(id)
            .and_then(|spec| spec.resolve(toolchain, None, folder))
            .and_then(|(program, _)| behind_rustup(program, id, toolchain, folder)),
    };
    (Group::ALL.iter())
        .map(|group| GroupState {
            group: *group,
            base: base(*group, toolchain),
            tools: (TOOLS.iter())
                .filter(|tool| tool.group == *group)
                .map(|tool| ToolState {
                    tool,
                    found: find(tool),
                })
                .collect(),
        })
        .collect()
}

pub(super) fn run(id: &str, name: String, command: String) -> RunConfig {
    RunConfig {
        id: format!("{BUILTIN_PREFIX}tools:{id}"),
        name,
        command,
        ..RunConfig::default()
    }
}

pub(super) fn words(parts: &[&str]) -> String {
    let quoted: Vec<String> = parts.iter().map(|part| literal(part)).collect();
    quoted.join(" ")
}

/// Makes the checkout's virtual environment, `.venv` in its folder: with
/// uv when it is there (which also picks a Python), else with the Python
/// on the path. `Err` says what to install first.
pub fn create_environment(toolchain: &Toolchain) -> Result<RunConfig, String> {
    let name = "Create .venv".to_string();
    if let Some(uv) = toolchain.tool(None, "uv") {
        // `--seed` puts pip in it, as `python -m venv` does.
        let command = words(&[&uv.to_string_lossy(), "venv", "--seed", ".venv"]);
        return Ok(run("venv", name, command));
    }
    let python = (toolchain.tool(None, "python3"))
        .or_else(|| toolchain.tool(None, "python"))
        .ok_or(
            "No Python was found on the PATH of the project's terminals. Install Python first.",
        )?;
    let command = words(&[&python.to_string_lossy(), "-m", "venv", ".venv"]);
    Ok(run("venv", name, command))
}

const JS_DEBUG_SCRIPT: &str = "set -e\n\
    url=$(curl -fsSL https://api.github.com/repos/microsoft/vscode-js-debug/releases/latest \
    | grep -o 'https://[^\"]*js-debug-dap-[^\"]*\\.tar\\.gz' | head -n 1)\n\
    test -n \"$url\" || { echo 'No js-debug-dap archive was found in the latest release.'; exit 1; }\n\
    echo \"Downloading $url\"\n\
    mkdir -p \"$HOME/.local/share\"\n\
    curl -fsSL \"$url\" | tar -xz -C \"$HOME/.local/share\"\n\
    echo \"js-debug is in $HOME/.local/share/js-debug\"";

/// The runs that install `tools`, as few as their installers allow: one
/// `pip install` for the Python packages, one `npm install -g`, and so on.
/// `Err` says what is in the way of the first that cannot be installed.
pub fn install(tools: &[&Tool], toolchain: &Toolchain) -> Result<Vec<RunConfig>, String> {
    let ids = |kind: fn(&Installer) -> bool| {
        let chosen: Vec<&&Tool> = tools.iter().filter(|tool| kind(&tool.installer)).collect();
        let id: Vec<&str> = chosen.iter().map(|tool| tool.id).collect();
        let names: Vec<&str> = chosen.iter().map(|tool| tool.name).collect();
        (id.join("+"), format!("Install {}", names.join(", ")))
    };
    let mut runs = Vec::new();

    let packages: Vec<&str> = (tools.iter())
        .filter_map(|tool| match tool.installer {
            Installer::Pip(package) => Some(package),
            _ => None,
        })
        .collect();
    if !packages.is_empty() {
        let python = match base(Group::Python, toolchain) {
            Base::Ready(python) => python,
            Base::NoEnvironment(_) => {
                return Err(
                    "This checkout has no virtual environment. Create one first: \
                            nothing is installed into a Python outside the project."
                        .into(),
                )
            }
            Base::Missing => return Err("No Python was found for this checkout.".into()),
        };
        let python = python.to_string_lossy().into_owned();
        let has_pip = !importable(Path::new(&python), toolchain, &["pip"]).is_empty();
        let mut command: Vec<&str> = Vec::new();
        let uv = toolchain
            .tool(None, "uv")
            .map(|uv| uv.to_string_lossy().into_owned());
        match (has_pip, &uv) {
            (true, _) => command.extend([python.as_str(), "-m", "pip", "install"]),
            // An environment made by `uv venv` has no pip of its own.
            (false, Some(uv)) => {
                command.extend([uv.as_str(), "pip", "install", "--python", python.as_str()])
            }
            (false, None) => {
                return Err(format!(
                    "The environment has no pip and uv is not installed. Run: {python} -m ensurepip"
                ))
            }
        }
        command.extend(packages.iter());
        let (id, name) = ids(|installer| matches!(installer, Installer::Pip(_)));
        runs.push(run(&id, name, words(&command)));
    }

    let programs: Vec<&str> = (tools.iter())
        .filter_map(|tool| match tool.installer {
            Installer::Go(package) => Some(package),
            _ => None,
        })
        .collect();
    if !programs.is_empty() {
        let go = (toolchain.tool(None, "go"))
            .ok_or("Go was not found on the PATH of the project's terminals. Install Go first.")?;
        let go = go.to_string_lossy().into_owned();
        let (id, name) = ids(|installer| matches!(installer, Installer::Go(_)));
        // `go install` takes the packages of one module at a time.
        let steps: Vec<String> = (programs.iter())
            .map(|package| words(&[&go, "install", package]))
            .collect();
        let command = match steps.as_slice() {
            [one] => one.clone(),
            many => words(&["sh", "-c", &many.join(" && ")]),
        };
        runs.push(run(&id, name, command));
    }

    let mut packages: Vec<&str> = Vec::new();
    for tool in tools {
        if let Installer::Npm(wanted) = tool.installer {
            for package in wanted {
                if !packages.contains(package) {
                    packages.push(package);
                }
            }
        }
    }
    if !packages.is_empty() {
        let npm = (toolchain.tool(None, "npm")).ok_or(
            "npm was not found on the PATH of the project's terminals. Install Node.js first.",
        )?;
        let npm = npm.to_string_lossy().into_owned();
        let mut command = vec![npm.as_str(), "install", "-g"];
        command.extend(packages.iter());
        let (id, name) = ids(|installer| matches!(installer, Installer::Npm(_)));
        runs.push(run(&id, name, words(&command)));
    }

    let components: Vec<&str> = (tools.iter())
        .filter_map(|tool| match tool.installer {
            Installer::Rustup(component) => Some(component),
            _ => None,
        })
        .collect();
    if !components.is_empty() {
        let rustup = (toolchain.tool(None, "rustup")).ok_or(
            "rustup was not found on the PATH of the project's terminals. Install Rust from https://rustup.rs first.",
        )?;
        let rustup = rustup.to_string_lossy().into_owned();
        // Run in the checkout, so a `rust-toolchain.toml` there names the
        // toolchain the component goes into.
        let mut command = vec![rustup.as_str(), "component", "add"];
        command.extend(components.iter());
        let (id, name) = ids(|installer| matches!(installer, Installer::Rustup(_)));
        runs.push(run(&id, name, words(&command)));
    }

    if tools
        .iter()
        .any(|tool| tool.installer == Installer::JsDebug)
    {
        for needed in ["curl", "tar"] {
            if toolchain.tool(None, needed).is_none() {
                return Err(format!(
                    "{needed} was not found, which downloading js-debug needs."
                ));
            }
        }
        let (id, name) = ids(|installer| matches!(installer, Installer::JsDebug));
        runs.push(run(&id, name, words(&["sh", "-c", JS_DEBUG_SCRIPT])));
    }
    Ok(runs)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::run::{resolve, RunContext};

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    fn toolchain(folder: &Path, venv: bool, variables: &[(&str, &Path)]) -> Toolchain {
        let bin = folder.join("bin");
        let mut environment: Vec<(String, String)> = (variables.iter())
            .map(|(name, value)| (name.to_string(), value.to_string_lossy().into_owned()))
            .collect();
        // Keeps the machine's own tools out of what is found.
        for name in ["GOBIN", "GOPATH", "SOCODE_JS_DEBUG"] {
            if !environment.iter().any(|(key, _)| key == name) {
                environment.push((
                    name.into(),
                    folder.join("none").to_string_lossy().into_owned(),
                ));
            }
        }
        Toolchain {
            venv: venv.then(|| folder.join("p/.venv")),
            search_path: bin.to_string_lossy().into_owned(),
            environment,
        }
    }

    fn spawned(config: &RunConfig, folder: &Path, toolchain: &Toolchain) -> Vec<String> {
        let context = RunContext::new(folder, folder);
        let spawn = resolve(config, &context, toolchain).unwrap();
        let mut all = vec![spawn.command];
        all.extend(spawn.args);
        all
    }

    #[test]
    fn tools_are_found_where_the_features_look_for_them() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let project = root.join("p");
        touch(&project.join(".venv/bin/python"));
        touch(&project.join(".venv/bin/ruff"));
        touch(&project.join("node_modules/.bin/vtsls"));
        touch(&root.join("gobin/dlv"));
        touch(&root.join("bin/go"));
        touch(&root.join("share/js-debug/src/dapDebugServer.js"));
        let mut toolchain = toolchain(
            root,
            true,
            &[
                ("GOBIN", &root.join("gobin")),
                ("SOCODE_JS_DEBUG", &root.join("share/js-debug")),
            ],
        );
        // The venv's programs are on the path, as `Toolchain` makes it.
        toolchain.search_path = format!(
            "{}:{}",
            project.join(".venv/bin").display(),
            toolchain.search_path
        );
        let found = survey(&toolchain, &project);
        let state = |id: &str| {
            (found.iter().flat_map(|group| &group.tools))
                .find(|state| state.tool.id == id)
                .unwrap()
                .found
                .clone()
        };
        assert_eq!(state("ruff"), Some(project.join(".venv/bin/ruff")));
        assert_eq!(state("basedpyright"), None);
        // The stand-in interpreter imports nothing.
        assert_eq!(state("debugpy"), None);
        assert_eq!(
            state("typescript"),
            Some(project.join("node_modules/.bin/vtsls"))
        );
        assert_eq!(state("vue"), None);
        // gopls is not asked about: `~/go/bin` is looked in too, and is the machine's.
        assert_eq!(state("dlv"), Some(root.join("gobin/dlv")));
        assert_eq!(
            state("js-debug"),
            Some(root.join("share/js-debug/src/dapDebugServer.js"))
        );
        let bases: Vec<&Base> = found.iter().map(|group| &group.base).collect();
        assert_eq!(
            bases,
            [
                &Base::Ready(project.join(".venv/bin/python")),
                &Base::Ready(root.join("bin/go")),
                &Base::Missing,
                &Base::Missing,
            ]
        );
        let missing: Vec<&str> = found[0].missing().iter().map(|tool| tool.id).collect();
        assert_eq!(missing, ["basedpyright", "debugpy", "pytest"]);
        // Every tool belongs to a group that is shown, under an id of its own.
        for tool in TOOLS {
            assert_eq!(super::tool(tool.id), Some(tool));
        }
    }

    #[test]
    fn installs_are_one_run_per_installer_with_every_word_whole() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("with space");
        for name in ["go", "npm", "curl", "tar", "uv", "rustup"] {
            touch(&root.join("bin").join(name));
        }
        touch(&root.join("p/.venv/bin/python"));
        let toolchain = toolchain(&root, true, &[]);
        let all: Vec<&Tool> = TOOLS.iter().collect();
        let runs = install(&all, &toolchain).unwrap();
        let names: Vec<&str> = runs.iter().map(|run| run.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "Install basedpyright, ruff, debugpy, pytest",
                "Install gopls, Delve (dlv)",
                "Install vtsls, Vue language server",
                "Install rust-analyzer",
                "Install js-debug",
            ]
        );
        assert!(runs.iter().all(|run| run.is_builtin()));
        let text = |path: &str| root.join(path).to_string_lossy().into_owned();
        // The stand-in interpreter has no pip, so uv installs for it.
        assert_eq!(
            spawned(&runs[0], &root, &toolchain),
            [
                &text("bin/uv"),
                "pip",
                "install",
                "--python",
                &text("p/.venv/bin/python"),
                "basedpyright",
                "ruff",
                "debugpy",
                "pytest"
            ]
        );
        let go = spawned(&runs[1], &root, &toolchain);
        assert_eq!(go[..2], ["sh", "-c"]);
        assert!(
            go[2].contains("install golang.org/x/tools/gopls@latest && "),
            "{}",
            go[2]
        );
        assert!(go[2].ends_with("install github.com/go-delve/delve/cmd/dlv@latest"));
        assert_eq!(
            spawned(&runs[2], &root, &toolchain),
            [
                &text("bin/npm"),
                "install",
                "-g",
                "@vtsls/language-server",
                "@vue/language-server",
                "typescript"
            ]
        );
        // The script reaches the shell as written, its own variables whole.
        assert_eq!(
            spawned(&runs[3], &root, &toolchain),
            [&text("bin/rustup"), "component", "add", "rust-analyzer"]
        );
        let script = spawned(&runs[4], &root, &toolchain);
        assert_eq!(script[..2], ["sh", "-c"]);
        assert_eq!(script[2], JS_DEBUG_SCRIPT);
        assert!(script[2].contains("tar -xz -C \"$HOME/.local/share\""));

        let one = install(&[tool("gopls").unwrap()], &toolchain).unwrap();
        assert_eq!(
            spawned(&one[0], &root, &toolchain),
            [
                &text("bin/go"),
                "install",
                "golang.org/x/tools/gopls@latest"
            ]
        );
        let made = create_environment(&toolchain).unwrap();
        assert_eq!(
            spawned(&made, &root, &toolchain),
            [&text("bin/uv"), "venv", "--seed", ".venv"]
        );
    }

    #[test]
    fn a_project_needs_the_tools_of_the_languages_it_shows() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let ids = |folder: &Path| -> Vec<&str> {
            (needed(super::super::languages::detect(folder)).iter())
                .map(|tool| tool.id)
                .collect()
        };
        touch(&root.join("notes.md"));
        assert!(ids(root).is_empty());
        touch(&root.join("pyproject.toml"));
        assert_eq!(ids(root), ["basedpyright", "ruff", "debugpy"]);
        // A service and a web folder side by side, one level in.
        touch(&root.join("api/go.mod"));
        std::fs::create_dir_all(root.join("web")).unwrap();
        std::fs::write(
            root.join("web/package.json"),
            "{\"dependencies\": {\"react\": \"1\"}}",
        )
        .unwrap();
        assert_eq!(
            ids(root),
            [
                "basedpyright",
                "ruff",
                "debugpy",
                "gopls",
                "dlv",
                "typescript",
                "js-debug"
            ]
        );
        std::fs::write(
            root.join("web/package.json"),
            "{\"dependencies\": {\"vue\": \"3\"}}",
        )
        .unwrap();
        assert!(ids(root).contains(&"vue"));
        // What is installed for a project is not the project.
        touch(&root.join("node_modules/x/go.mod"));
        touch(&root.join("deep/er/more/Pipfile"));
        assert_eq!(ids(&root.join("deep")), Vec::<&str>::new());
    }

    #[cfg(unix)]
    #[test]
    fn rustup_standing_in_for_a_tool_is_not_the_tool() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let project = root.join("p");
        std::fs::create_dir_all(&project).unwrap();
        // A rustup that knows of the component only once `has` is there.
        let rustup = root.join("bin/rustup");
        touch(&rustup);
        let real = root.join("toolchain/bin/rust-analyzer");
        std::fs::write(
            &rustup,
            format!(
                "#!/bin/sh\ntest -f '{}' || exit 1\necho '{}'\n",
                root.join("has").display(),
                real.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&rustup, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&rustup, root.join("bin/rust-analyzer")).unwrap();
        let tools = toolchain(&root, false, &[]);
        let found = || {
            let rust = (survey(&tools, &project).into_iter())
                .find(|group| group.group == Group::Rust)
                .unwrap();
            assert_eq!(rust.base, Base::Ready(root.join("bin/rustup")));
            rust.tools[0].found.clone()
        };
        assert_eq!(found(), None);
        touch(&real);
        touch(&root.join("has"));
        assert_eq!(found(), Some(real.clone()));

        // A rust-analyzer of its own on the path is taken as it is.
        std::fs::remove_file(root.join("bin/rust-analyzer")).unwrap();
        touch(&root.join("bin/rust-analyzer"));
        assert_eq!(found(), Some(root.join("bin/rust-analyzer")));

        // Rust alone asks for nothing: its server is off until switched on.
        let rust: Languages = [ProjectLanguage::Rust].into_iter().collect();
        assert!(needed(rust).is_empty());
        let without = Toolchain::default();
        let refused = install(&[tool("rust-analyzer").unwrap()], &without).unwrap_err();
        assert!(refused.contains("rustup.rs"), "{refused}");
    }

    #[test]
    fn what_is_in_the_way_of_an_install_is_said() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        touch(&root.join("bin/python3"));
        let bare = toolchain(root, false, &[]);
        assert_eq!(
            base(Group::Python, &bare),
            Base::NoEnvironment(root.join("bin/python3"))
        );
        let refused = |id: &str| install(&[tool(id).unwrap()], &bare).unwrap_err();
        assert!(refused("ruff").contains("no virtual environment"));
        assert!(refused("gopls").contains("Install Go first"));
        assert!(refused("vue").contains("Install Node.js first"));
        assert!(refused("js-debug").contains("curl was not found"));
        // Without uv the environment is made by the Python on the path.
        let made = create_environment(&bare).unwrap();
        assert_eq!(
            spawned(&made, root, &bare),
            [
                root.join("bin/python3").to_string_lossy().as_ref(),
                "-m",
                "venv",
                ".venv"
            ]
        );
        let nothing = Toolchain {
            search_path: root.join("empty").to_string_lossy().into_owned(),
            ..bare
        };
        assert!(create_environment(&nothing)
            .unwrap_err()
            .contains("Install Python first"));
    }
}
