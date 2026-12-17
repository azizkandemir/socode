//! A checkout's Python virtual environments: which folders are one, what
//! each says about itself, and the commands that make one, fill it from
//! the project's dependency files and remove it.
//!
//! This is the one definition of a virtual environment: the terminals that
//! activate one, the toolchain that takes its interpreter, the project scan
//! and the "Python environments" page all ask `is_environment`. Which of a
//! checkout's environments is used stays where it always was, in the
//! project's terminal setup (`TerminalSetup::venv`), so terminals, agents,
//! code insight, Run and Debug cannot disagree.
//!
//! As with `tools`, nothing runs from here: `create` and `install` give a
//! run configuration, and the caller starts it where the user sees it.
use super::run::RunConfig;
use super::toolchain::Toolchain;
use super::tools::{importable, run, words};
use crate::terminal_setup::Venv;
use std::path::{Component, Path, PathBuf};

/// The file every virtual environment has at its top.
pub const CONFIG: &str = "pyvenv.cfg";

fn bin_folder() -> &'static str {
    if cfg!(windows) {
        "Scripts"
    } else {
        "bin"
    }
}

/// Whether `folder` is a virtual environment: it has a `pyvenv.cfg`, as
/// `python -m venv`, uv and virtualenv all write, or at least the
/// `activate` script of an environment made by a virtualenv older than that.
pub fn is_environment(folder: &Path) -> bool {
    if folder.join(CONFIG).is_file() {
        return true;
    }
    let bin = folder.join(bin_folder());
    bin.join("activate").is_file() || bin.join("activate.bat").is_file()
}

/// The environment's interpreter, when it is there.
pub fn interpreter(folder: &Path) -> Option<PathBuf> {
    let bin = folder.join(bin_folder());
    ["python", "python3", "python.exe"]
        .iter()
        .map(|name| bin.join(name))
        .find(|path| path.exists())
}

/// The virtual environment folder that owns `python` (for example,
/// `<env>/bin/python` or `<env>\Scripts\python.exe`), if `python` sits inside
/// a virtual environment.
pub fn environment_of_interpreter(python: &Path) -> Option<PathBuf> {
    let bin = python.parent()?;
    let bin_name = bin.file_name()?.to_str()?;
    let is_bin = bin_name == "bin" || bin_name.eq_ignore_ascii_case("scripts");
    if !is_bin {
        return None;
    }
    let folder = bin.parent()?;
    is_environment(folder).then(|| folder.to_path_buf())
}

fn has_env_key(env: &[(String, String)], key: &str) -> bool {
    env.iter().any(|(existing, _)| {
        if cfg!(windows) {
            existing.eq_ignore_ascii_case(key)
        } else {
            existing == key
        }
    })
}

fn venv_path_value(venv_bin: &Path, base_path: &str, exclude_venv: Option<&Path>) -> String {
    let excluded_bin = exclude_venv.map(|venv| venv.join(bin_folder()));
    let mut parts = vec![venv_bin.to_path_buf()];
    for entry in std::env::split_paths(base_path) {
        if entry == venv_bin {
            continue;
        }
        if excluded_bin.as_deref() == Some(entry.as_path()) {
            continue;
        }
        parts.push(entry);
    }
    std::env::join_paths(parts).map_or_else(
        |_| {
            let separator = if cfg!(windows) { ";" } else { ":" };
            if base_path.is_empty() {
                venv_bin.to_string_lossy().into_owned()
            } else {
                format!("{}{separator}{base_path}", venv_bin.to_string_lossy())
            }
        },
        |joined| joined.to_string_lossy().into_owned(),
    )
}

/// Adds `VIRTUAL_ENV` and a `PATH` with `python`'s bin folder first when
/// `python` belongs to a virtual environment. Never overrides variables already
/// present in `env` and never mutates the current process or `toolchain`.
pub fn apply_interpreter_environment(
    python: &Path,
    env: &mut Vec<(String, String)>,
    toolchain: &Toolchain,
) {
    let Some(venv) = environment_of_interpreter(python) else {
        return;
    };
    let Some(venv_bin) = python.parent() else {
        return;
    };
    if !has_env_key(env, "VIRTUAL_ENV") {
        env.push(("VIRTUAL_ENV".into(), venv.to_string_lossy().into_owned()));
    }
    if !has_env_key(env, "PATH") {
        let base_path = if !toolchain.search_path.is_empty() {
            toolchain.search_path.clone()
        } else {
            std::env::var("PATH").unwrap_or_default()
        };
        let exclude = toolchain
            .venv
            .as_deref()
            .filter(|other| *other != venv.as_path());
        let path = venv_path_value(venv_bin, &base_path, exclude);
        env.push(("PATH".into(), path));
    }
}

/// Returns a copy of `toolchain.environment` adjusted so `VIRTUAL_ENV` and
/// `PATH` reflect `python`'s virtual environment when `python` belongs to one.
pub fn toolchain_environment_for_interpreter(
    python: &Path,
    toolchain: &Toolchain,
) -> Vec<(String, String)> {
    let Some(venv) = environment_of_interpreter(python) else {
        return toolchain.environment.clone();
    };
    let Some(venv_bin) = python.parent() else {
        return toolchain.environment.clone();
    };
    let mut env = toolchain.environment.clone();
    let base_path = env
        .iter()
        .rev()
        .find(|(key, _)| {
            if cfg!(windows) {
                key.eq_ignore_ascii_case("PATH")
            } else {
                key == "PATH"
            }
        })
        .map(|(_, value)| value.clone())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| {
            if !toolchain.search_path.is_empty() {
                toolchain.search_path.clone()
            } else {
                std::env::var("PATH").unwrap_or_default()
            }
        });
    env.retain(|(key, _)| {
        if cfg!(windows) {
            !key.eq_ignore_ascii_case("VIRTUAL_ENV") && !key.eq_ignore_ascii_case("PATH")
        } else {
            key != "VIRTUAL_ENV" && key != "PATH"
        }
    });
    let exclude = toolchain
        .venv
        .as_deref()
        .filter(|other| *other != venv.as_path());
    env.push(("VIRTUAL_ENV".into(), venv.to_string_lossy().into_owned()));
    env.push((
        "PATH".into(),
        venv_path_value(venv_bin, &base_path, exclude),
    ));
    env
}

/// One virtual environment, as its `pyvenv.cfg` describes it. The
/// interpreter is not run to learn any of this.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    pub path: PathBuf,
    /// "3.12.4"; `None` when the file does not say.
    pub version: Option<String>,
    /// The folder of the Python it was made from.
    pub base: Option<String>,
    /// Made by uv, which leaves pip out unless asked.
    pub uv: bool,
    /// `None` for an environment whose Python has gone (the base was
    /// uninstalled or upgraded away): it has to be made again.
    pub python: Option<PathBuf>,
}

impl Environment {
    /// "3.12", for making it again with the same Python.
    pub fn minor_version(&self) -> Option<String> {
        let version = self.version.as_deref()?;
        let mut parts = version.split('.');
        let (major, minor) = (parts.next()?, parts.next()?);
        let numbers = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
        (numbers(major) && numbers(minor)).then(|| format!("{major}.{minor}"))
    }
}

/// `key = value` lines of a `pyvenv.cfg`.
fn config(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_ascii_lowercase(), value.trim().to_owned()))
        .collect()
}

/// What the environment in `folder` says about itself; `None` when the
/// folder is not one.
pub fn read(folder: &Path) -> Option<Environment> {
    if !is_environment(folder) {
        return None;
    }
    let lines = config(&std::fs::read_to_string(folder.join(CONFIG)).unwrap_or_default());
    let value = |key: &str| {
        (lines.iter())
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.clone())
            .filter(|value| !value.is_empty())
    };
    // `version` is venv's and `version_info` uv's and virtualenv's, which
    // may end in ".final.0".
    let version = value("version").or_else(|| value("version_info")).map(|v| {
        let numbers: Vec<&str> = (v.split('.'))
            .take_while(|part| part.chars().all(|c| c.is_ascii_digit()) && !part.is_empty())
            .take(3)
            .collect();
        match numbers.is_empty() {
            true => v.clone(),
            false => numbers.join("."),
        }
    });
    Some(Environment {
        path: folder.to_path_buf(),
        version,
        base: value("home"),
        uv: value("uv").is_some(),
        python: interpreter(folder),
    })
}

/// How many folders one look goes through.
const FOLDERS: usize = 400;

fn folders(of: &Path) -> Vec<PathBuf> {
    let mut found: Vec<PathBuf> = (std::fs::read_dir(of).into_iter().flatten().flatten())
        .take(FOLDERS)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    found.sort();
    found
}

/// The environments of a checkout in `folder`: the folders right inside it
/// and inside those (`api/.venv`), under any name, and those at the top of
/// `project` when the checkout is a worktree that shares them. The
/// checkout's own come first.
pub fn find(folder: &Path, project: &Path) -> Vec<Environment> {
    let mut found: Vec<Environment> = Vec::new();
    let mut looked = 0;
    for top in folders(folder) {
        if let Some(environment) = read(&top) {
            found.push(environment);
            continue;
        }
        let name = top.file_name().unwrap_or_default().to_string_lossy();
        let skipped =
            name.starts_with('.') || matches!(&*name, "node_modules" | "vendor" | "target");
        if skipped || looked >= FOLDERS {
            continue;
        }
        for inner in folders(&top) {
            looked += 1;
            found.extend(read(&inner));
        }
    }
    if folder != project {
        found.extend(folders(project).iter().filter_map(|top| read(top)));
    }
    found
}

/// `environment` as the terminal setup names it: relative to the checkout
/// when it is inside (so that a worktree with a folder of the same name
/// uses its own), else whole.
pub fn setting(environment: &Path, folder: &Path) -> Venv {
    let path = environment.strip_prefix(folder).unwrap_or(environment);
    Venv::Path(path.to_string_lossy().into_owned())
}

/// A Python the machine has, for making an environment from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interpreter {
    pub path: PathBuf,
    /// "3.12", from the program's name.
    pub version: String,
}

/// "3.12" of `python3.12`.
fn named_version(name: &str) -> Option<String> {
    let version = name.strip_prefix("python")?;
    let (major, minor) = version.split_once('.')?;
    let numbers = |text: &str| !text.is_empty() && text.chars().all(|c| c.is_ascii_digit());
    (numbers(major) && numbers(minor)).then(|| version.to_owned())
}

fn version_key(version: &str) -> (u32, u32) {
    let mut parts = version.split('.').map(|part| part.parse().unwrap_or(0));
    (parts.next().unwrap_or(0), parts.next().unwrap_or(0))
}

/// The Pythons on the path of the project's terminals, one per version,
/// newest first. An environment's own `bin` is not a Python to make
/// another from.
pub fn interpreters(toolchain: &Toolchain) -> Vec<Interpreter> {
    let mut found: Vec<Interpreter> = Vec::new();
    for folder in std::env::split_paths(&toolchain.search_path) {
        if folder.parent().is_some_and(is_environment) {
            continue;
        }
        let mut names: Vec<String> = (std::fs::read_dir(&folder).into_iter().flatten().flatten())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.starts_with("python"))
            .collect();
        names.sort();
        for name in names {
            let path = folder.join(&name);
            // `python3` is a link to `python3.12` more often than not.
            let version = named_version(&name).or_else(|| {
                let target = std::fs::canonicalize(&path).ok()?;
                matches!(name.as_str(), "python" | "python3")
                    .then(|| named_version(&target.file_name()?.to_string_lossy()))
                    .flatten()
            });
            let Some(version) = version else { continue };
            if path.is_file() && !found.iter().any(|known| known.version == version) {
                found.push(Interpreter { path, version });
            }
        }
    }
    found.sort_by_key(|interpreter| std::cmp::Reverse(version_key(&interpreter.version)));
    found
}

/// A new environment's folder as typed, relative to the checkout: `.venv`,
/// `envs/py312`. `Err` says what is wrong with it.
pub fn checked_name(name: &str, folder: &Path) -> Result<String, String> {
    let name = name.trim().trim_end_matches('/');
    if name.is_empty() {
        return Err("Give the environment's folder a name, such as .venv.".into());
    }
    let path = Path::new(name);
    let plain = path
        .components()
        .all(|part| matches!(part, Component::Normal(_)));
    if !plain {
        return Err(
            "The folder is given relative to the checkout, without \"..\" or a leading slash."
                .into(),
        );
    }
    if folder.join(path).exists() {
        return Err(format!("{name} is there already."));
    }
    Ok(name.to_owned())
}

/// The run that makes an environment called `name` (as `checked_name` gave
/// it) in the checkout. `python` is what to make it from: nothing for the
/// default, a version ("3.12") or an interpreter's path. With uv it is
/// uv's to find, and to download when the machine has no such Python;
/// without uv it must be on the path. `Err` says what to install first.
pub fn create(toolchain: &Toolchain, name: &str, python: &str) -> Result<RunConfig, String> {
    let python = python.trim();
    let title = format!("Create {name}");
    let id = format!("venv:{name}");
    if let Some(uv) = toolchain.tool(None, "uv") {
        let uv = uv.to_string_lossy().into_owned();
        // `--seed` puts pip in it, as `python -m venv` does.
        let mut command = vec![uv.as_str(), "venv", "--seed"];
        if !python.is_empty() {
            command.extend(["--python", python]);
        }
        command.push(name);
        return Ok(run(&id, title, words(&command)));
    }
    let base = match python {
        "" => (toolchain.tool(None, "python3"))
            .or_else(|| toolchain.tool(None, "python"))
            .ok_or(
                "No Python was found on the PATH of the project's terminals. Install Python first.",
            )?,
        path if path.contains(['/', '\\']) => {
            let path = PathBuf::from(path);
            if !path.is_file() {
                return Err(format!("{} is not a Python interpreter.", path.display()));
            }
            path
        }
        version => (interpreters(toolchain).into_iter())
            .find(|known| known.version == version)
            .map(|known| known.path)
            .or_else(|| toolchain.tool(None, &format!("python{version}")))
            .ok_or_else(|| {
                format!(
                    "Python {version} was not found on the PATH of the project's terminals. \
                     Install it, or install uv, which downloads the Python an environment asks for."
                )
            })?,
    };
    let command = words(&[&base.to_string_lossy(), "-m", "venv", name]);
    Ok(run(&id, title, command))
}

/// The files of the checkout an environment can be filled from, as they
/// are shown and passed on: `requirements.txt` and its kin at the top and
/// in `requirements/`, and `pyproject.toml` for the project itself.
pub fn sources(folder: &Path) -> Vec<String> {
    let listed = |inside: &str| {
        let mut names: Vec<String> = (std::fs::read_dir(folder.join(inside)).into_iter())
            .flatten()
            .flatten()
            .take(FOLDERS)
            .filter(|entry| entry.path().is_file())
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| name.ends_with(".txt"))
            .filter(|name| !inside.is_empty() || name.starts_with("requirements"))
            .map(|name| match inside {
                "" => name,
                inside => format!("{inside}/{name}"),
            })
            .collect();
        names.sort();
        names
    };
    let mut found = listed("");
    // The plain one first: it is the one most projects mean.
    found.sort_by_key(|name| name != "requirements.txt");
    found.extend(listed("requirements"));
    if folder.join("pyproject.toml").is_file() {
        found.push("pyproject.toml".into());
    }
    found
}

/// The run that installs what `sources` (of `sources`) list into
/// `environment`: requirement files with `-r`, and `pyproject.toml` as the
/// project itself, editable. Asks the interpreter whether it has pip: not
/// for the interface thread.
pub fn install(
    toolchain: &Toolchain,
    environment: &Path,
    sources: &[String],
) -> Result<RunConfig, String> {
    if sources.is_empty() {
        return Err("Choose what to install from first.".into());
    }
    let python = interpreter(environment).ok_or_else(|| {
        format!(
            "{} has no interpreter. Make it again first.",
            environment.display()
        )
    })?;
    let python = python.to_string_lossy().into_owned();
    let has_pip = !importable(Path::new(&python), toolchain, &["pip"]).is_empty();
    let uv = (toolchain.tool(None, "uv")).map(|uv| uv.to_string_lossy().into_owned());
    let mut command: Vec<&str> = Vec::new();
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
    for source in sources {
        match source.as_str() {
            "pyproject.toml" => command.extend(["-e", "."]),
            file => command.extend(["-r", file]),
        }
    }
    let name = environment
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    Ok(run(
        &format!("venv-install:{name}"),
        format!("Install into {name}"),
        words(&command),
    ))
}

/// Deletes the environment at `environment` with everything installed in
/// it. Only a folder that is an environment, inside the checkout or the
/// project and not either of them, is ever deleted.
pub fn remove(environment: &Path, folder: &Path, project: &Path) -> Result<(), String> {
    let shown = environment.display();
    let inside = [folder, project]
        .iter()
        .any(|root| environment != *root && environment.starts_with(root));
    if !inside {
        return Err(format!("{shown} is not inside the project."));
    }
    let link =
        std::fs::symlink_metadata(environment).is_ok_and(|meta| meta.file_type().is_symlink());
    if link {
        // The link goes, never what it points at.
        return std::fs::remove_file(environment)
            .map_err(|error| format!("Could not remove {shown}: {error}"));
    }
    if !is_environment(environment) {
        return Err(format!("{shown} is not a virtual environment."));
    }
    std::fs::remove_dir_all(environment)
        .map_err(|error| format!("Could not delete {shown}: {error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::run::{resolve, RunContext};

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn toolchain(root: &Path) -> Toolchain {
        let search_path = root.join("bin").to_string_lossy().into_owned();
        Toolchain {
            venv: None,
            environment: vec![("PATH".into(), search_path.clone())],
            search_path,
        }
    }

    fn spawned(config: &RunConfig, folder: &Path, toolchain: &Toolchain) -> Vec<String> {
        let spawn = resolve(config, &RunContext::new(folder, folder), toolchain).unwrap();
        let mut line = vec![spawn.command];
        line.extend(spawn.args);
        line
    }

    #[test]
    fn an_environment_is_known_by_its_config_and_says_what_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        assert!(!is_environment(root));
        assert_eq!(read(root), None);

        // As `python -m venv` writes it.
        write(
            &root.join(".venv/pyvenv.cfg"),
            "home = /opt/python/bin\ninclude-system-site-packages = false\nversion = 3.12.4\n",
        );
        touch(&root.join(".venv/bin/python"));
        let venv = read(&root.join(".venv")).unwrap();
        assert_eq!(venv.version.as_deref(), Some("3.12.4"));
        assert_eq!(venv.minor_version().as_deref(), Some("3.12"));
        assert_eq!(venv.base.as_deref(), Some("/opt/python/bin"));
        assert_eq!(venv.python, Some(root.join(".venv/bin/python")));
        assert!(!venv.uv);

        // As uv and virtualenv write it; this one's Python has gone.
        write(
            &root.join("py/pyvenv.cfg"),
            "home = /x\nuv = 0.5.1\nversion_info = 3.13.0.final.0\n",
        );
        let uv = read(&root.join("py")).unwrap();
        assert_eq!(uv.version.as_deref(), Some("3.13.0"));
        assert!(uv.uv);
        assert_eq!(uv.python, None);

        // An old virtualenv has only its scripts.
        touch(&root.join("old/bin/activate"));
        let old = read(&root.join("old")).unwrap();
        assert_eq!((old.minor_version(), old.version), (None, None));
        // A folder that merely holds a Python is not an environment.
        touch(&root.join("tools/bin/python"));
        assert!(!is_environment(&root.join("tools")));
    }

    #[test]
    fn a_checkout_lists_its_environments_and_its_projects() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let worktree = dir.path().join("worktree");
        for path in [
            project.join(".venv/pyvenv.cfg"),
            project.join("api/.venv/pyvenv.cfg"),
            project.join("api/deep/er/pyvenv.cfg"),
            project.join("node_modules/pkg/pyvenv.cfg"),
            worktree.join("env3.13/pyvenv.cfg"),
            worktree.join("src/app.py"),
        ] {
            touch(&path);
        }
        let paths = |folder: &Path| -> Vec<PathBuf> {
            (find(folder, &project).into_iter())
                .map(|found| found.path)
                .collect()
        };
        assert_eq!(
            paths(&project),
            [project.join(".venv"), project.join("api/.venv")]
        );
        // A worktree's own first, then what the project's top shares.
        assert_eq!(
            paths(&worktree),
            [worktree.join("env3.13"), project.join(".venv")]
        );
        assert_eq!(
            setting(&worktree.join("env3.13"), &worktree),
            Venv::Path("env3.13".into())
        );
        assert_eq!(
            setting(&project.join(".venv"), &worktree),
            Venv::Path(project.join(".venv").to_string_lossy().into_owned())
        );
    }

    #[test]
    fn an_environment_is_made_with_uv_or_with_a_python_on_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let text = |file: &str| root.join(file).to_string_lossy().into_owned();
        let project = root.join("p");
        std::fs::create_dir_all(&project).unwrap();
        touch(&root.join("bin/python3"));
        touch(&root.join("bin/python3.11"));
        touch(&root.join("bin/python3.9"));
        touch(&root.join("bin/python3-config"));
        let tools = toolchain(root);
        let versions: Vec<String> = (interpreters(&tools).into_iter())
            .map(|found| found.version)
            .collect();
        assert_eq!(versions, ["3.11", "3.9"]);

        let made = |python: &str| {
            create(&tools, ".venv", python).map(|config| spawned(&config, &project, &tools))
        };
        assert_eq!(
            made("").unwrap(),
            [&text("bin/python3"), "-m", "venv", ".venv"]
        );
        assert_eq!(
            made(" 3.9 ").unwrap(),
            [&text("bin/python3.9"), "-m", "venv", ".venv"]
        );
        assert_eq!(
            made(&text("bin/python3.11")).unwrap(),
            [&text("bin/python3.11"), "-m", "venv", ".venv"]
        );
        assert!(made("3.14")
            .unwrap_err()
            .contains("Python 3.14 was not found"));
        assert!(made("/no/such/python")
            .unwrap_err()
            .contains("not a Python"));

        // With uv the Python is uv's to find.
        touch(&root.join("bin/uv"));
        let config = create(&tools, "envs/py314", "3.14").unwrap();
        assert_eq!(config.name, "Create envs/py314");
        assert_eq!(
            spawned(&config, &project, &tools),
            [
                &text("bin/uv"),
                "venv",
                "--seed",
                "--python",
                "3.14",
                "envs/py314"
            ]
        );
        assert_eq!(
            spawned(&create(&tools, ".venv", "").unwrap(), &project, &tools),
            [&text("bin/uv"), "venv", "--seed", ".venv"]
        );

        // A name is a new folder inside the checkout.
        touch(&project.join("venv/pyvenv.cfg"));
        assert_eq!(checked_name(" envs/a/ ", &project).unwrap(), "envs/a");
        for (name, why) in [
            ("", "Give the environment"),
            ("../out", "relative to the checkout"),
            ("/tmp/x", "relative to the checkout"),
            ("venv", "is there already"),
        ] {
            let refused = checked_name(name, &project).unwrap_err();
            assert!(refused.contains(why), "{name}: {refused}");
        }
    }

    #[test]
    fn an_environment_is_filled_from_the_projects_dependency_files() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let text = |file: &str| root.join(file).to_string_lossy().into_owned();
        let project = root.join("p");
        for file in [
            "requirements-dev.txt",
            "requirements.txt",
            "notes.txt",
            "requirements/prod.txt",
            "requirements/README.md",
            "pyproject.toml",
        ] {
            touch(&project.join(file));
        }
        let found = sources(&project);
        assert_eq!(
            found,
            [
                "requirements.txt",
                "requirements-dev.txt",
                "requirements/prod.txt",
                "pyproject.toml"
            ]
        );

        let venv = project.join(".venv");
        touch(&venv.join("pyvenv.cfg"));
        let tools = toolchain(root);
        assert!(install(&tools, &venv, &found)
            .unwrap_err()
            .contains("has no interpreter"));
        touch(&venv.join("bin/python"));
        assert!(install(&tools, &venv, &[])
            .unwrap_err()
            .contains("Choose what to install"));
        // The stand-in interpreter has no pip: without uv that is said...
        assert!(install(&tools, &venv, &found)
            .unwrap_err()
            .contains("ensurepip"));
        // ...and with uv, uv installs for it.
        touch(&root.join("bin/uv"));
        let config = install(&tools, &venv, &found).unwrap();
        assert_eq!(config.name, "Install into .venv");
        assert_eq!(
            spawned(&config, &project, &tools),
            [
                &text("bin/uv"),
                "pip",
                "install",
                "--python",
                &text("p/.venv/bin/python"),
                "-r",
                "requirements.txt",
                "-r",
                "requirements-dev.txt",
                "-r",
                "requirements/prod.txt",
                "-e",
                "."
            ]
        );
    }

    #[test]
    fn only_an_environment_inside_the_project_is_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("p");
        let outside = dir.path().join("elsewhere/.venv");
        touch(&project.join(".venv/pyvenv.cfg"));
        touch(&project.join(".venv/lib/site.py"));
        touch(&project.join("src/app.py"));
        touch(&outside.join("pyvenv.cfg"));

        let refused = |path: &Path| remove(path, &project, &project).unwrap_err();
        assert!(refused(&outside).contains("not inside the project"));
        assert!(refused(&project).contains("not inside the project"));
        assert!(refused(&project.join("src")).contains("not a virtual environment"));
        assert!(outside.exists() && project.join("src/app.py").exists());

        remove(&project.join(".venv"), &project, &project).unwrap();
        assert!(!project.join(".venv").exists());

        // A link to an environment elsewhere goes; the environment stays.
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&outside, project.join("venv")).unwrap();
            remove(&project.join("venv"), &project, &project).unwrap();
            assert!(!project.join("venv").exists());
            assert!(outside.join("pyvenv.cfg").exists());
        }
    }

    #[test]
    fn interpreter_environment_detection_and_env_overlay() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let custom = root.join("venv3.14");
        touch(&custom.join("pyvenv.cfg"));
        touch(&custom.join("bin/python"));

        let win_venv = root.join("win-venv");
        touch(&win_venv.join("pyvenv.cfg"));
        touch(&win_venv.join("Scripts/python.exe"));

        let project_venv = root.join(".venv");
        touch(&project_venv.join("pyvenv.cfg"));
        touch(&project_venv.join("bin/python"));

        let system_py = root.join("usr/bin/python3");
        touch(&system_py);

        assert_eq!(
            environment_of_interpreter(&custom.join("bin/python")),
            Some(custom.clone())
        );
        assert_eq!(
            environment_of_interpreter(&win_venv.join("Scripts/python.exe")),
            Some(win_venv.clone())
        );
        assert_eq!(environment_of_interpreter(&system_py), None);

        let search_path =
            std::env::join_paths([project_venv.join("bin"), PathBuf::from("/usr/bin")])
                .unwrap()
                .to_string_lossy()
                .into_owned();
        let tools = Toolchain {
            venv: Some(project_venv.clone()),
            search_path: search_path.clone(),
            environment: vec![
                (
                    "VIRTUAL_ENV".into(),
                    project_venv.to_string_lossy().into_owned(),
                ),
                ("PATH".into(), search_path),
                ("KEEP_ME".into(), "yes".into()),
            ],
        };

        let mut env = vec![("FLASK_APP".into(), "app.py".into())];
        apply_interpreter_environment(&custom.join("bin/python"), &mut env, &tools);
        let map: std::collections::HashMap<_, _> = env.into_iter().collect();
        assert_eq!(map["FLASK_APP"], "app.py");
        assert_eq!(PathBuf::from(&map["VIRTUAL_ENV"]), custom);
        let entries: Vec<PathBuf> = std::env::split_paths(&map["PATH"]).collect();
        assert_eq!(entries.first(), Some(&custom.join("bin")));
        assert!(!entries.contains(&project_venv.join("bin")));

        let tc_env: std::collections::HashMap<_, _> =
            toolchain_environment_for_interpreter(&custom.join("bin/python"), &tools)
                .into_iter()
                .collect();
        assert_eq!(tc_env["KEEP_ME"], "yes");
        assert_eq!(PathBuf::from(&tc_env["VIRTUAL_ENV"]), custom);
        let tc_entries: Vec<PathBuf> = std::env::split_paths(&tc_env["PATH"]).collect();
        assert_eq!(tc_entries.first(), Some(&custom.join("bin")));
        assert!(!tc_entries.contains(&project_venv.join("bin")));
    }
}
