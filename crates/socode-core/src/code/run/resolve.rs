//! Turns a run configuration into the one process to start in a checkout:
//! the command line is split by shell rules, variables are filled in word
//! by word (so a path with spaces stays one argument), and a bare `python`
//! becomes the checkout's interpreter.
use super::config::RunConfig;
use super::variables::{used, RunContext, Values, Variable};
use crate::code::environments::apply_interpreter_environment;
use crate::code::spawn::Spawn;
use crate::code::toolchain::Toolchain;
use crate::terminal_setup::parse_environment;
use std::path::{Component, Path, PathBuf};

/// Why a configuration cannot be run in a context.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unresolved {
    /// The context has no value for a variable the configuration uses. Such
    /// a configuration is not offered, rather than shown as broken.
    Needs(Variable),
    /// There is no command.
    Empty,
    /// The command line has a quote that is never closed.
    Unbalanced,
}

impl std::fmt::Display for Unresolved {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Unresolved::Needs(variable) => variable.missing(),
            Unresolved::Empty => "The configuration has no command.",
            Unresolved::Unbalanced => "The command has a quote that is never closed.",
        })
    }
}

impl std::error::Error for Unresolved {}

fn split(line: &str) -> Result<Vec<String>, Unresolved> {
    shlex::split(line).ok_or(Unresolved::Unbalanced)
}

fn is_bare_python(command: &str) -> bool {
    matches!(command, "python" | "python3")
}

/// The last path segment of `command`, without a trailing `.exe`
/// (case-insensitive). Works for both `/` and `\` separators.
pub(crate) fn command_file_name(command: &str) -> &str {
    let name = command.rsplit(['/', '\\']).next().unwrap_or(command);
    let Some(stem_len) = name.len().checked_sub(4) else {
        return name;
    };
    if name
        .get(stem_len..)
        .is_some_and(|suffix| suffix.eq_ignore_ascii_case(".exe"))
    {
        name.get(..stem_len).unwrap_or(name)
    } else {
        name
    }
}

/// Whether `command` (a bare name or a path) names a Python interpreter
/// (`python`, `python3`, `python3.14`, `pythonw`, with optional `.exe`).
pub fn is_python_command(command: &str) -> bool {
    let name = command_file_name(command);
    let Some(version) = name
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("python"))
        .and_then(|_| name.get(6..))
    else {
        return false;
    };
    version.is_empty()
        || version.eq_ignore_ascii_case("w")
        || version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Whether `command` names a Python interpreter or a pytest entry point.
pub(crate) fn is_python_runner(command: &str) -> bool {
    is_python_command(command)
        || matches!(
            command_file_name(command).to_ascii_lowercase().as_str(),
            "pytest" | "py.test"
        )
}

fn is_windows_absolute(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(bytes[2], b'/' | b'\\'))
        || path.starts_with("\\\\")
}

fn expand_home(path: &str) -> PathBuf {
    let home = || std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"));
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return home().map_or_else(
            || PathBuf::from(path),
            |home| PathBuf::from(home).join(rest),
        );
    }
    PathBuf::from(path)
}

/// Normalizes `.` and `..` components without touching the filesystem or
/// following symlinks, so a virtual environment's `bin/python` symlink keeps
/// pointing into its own environment (`pyvenv.cfg`).
pub(crate) fn clean_path(path: &Path) -> PathBuf {
    let mut cleaned = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(cleaned.components().next_back(), Some(Component::Normal(_))) {
                    cleaned.pop();
                } else if !cleaned.has_root() {
                    cleaned.push(component);
                }
            }
            other => cleaned.push(other),
        }
    }
    if cleaned.as_os_str().is_empty() {
        PathBuf::from(".")
    } else {
        cleaned
    }
}

/// Resolves an explicit interpreter path (containing `/` or `\`, or starting
/// with `~/`) against `cwd`, without following symlinks. Bare command names
/// and foreign absolute paths are returned unchanged.
pub fn resolve_interpreter_path(command: &str, cwd: &Path) -> String {
    if !command.contains(['/', '\\']) {
        return command.to_owned();
    }
    if !cfg!(windows) && is_windows_absolute(command) {
        return command.to_owned();
    }
    let expanded = expand_home(command);
    let resolved = if expanded.is_absolute() {
        clean_path(&expanded)
    } else if !cwd.as_os_str().is_empty() {
        clean_path(&cwd.join(&expanded))
    } else {
        clean_path(&expanded)
    };
    resolved.to_string_lossy().into_owned()
}

/// Turns a Python run configuration into the non-shell configuration a
/// debugger can launch directly. A shell configuration qualifies only when
/// it is a plain Python command line with no pipes, lists, redirections,
/// command substitutions, or multiple lines.
pub fn debuggable_python(config: &RunConfig) -> Option<RunConfig> {
    let line = format!("{} {}", config.command.trim(), config.args.trim());
    let words = shlex::split(&line)?;
    let first = words.first()?;
    let python = matches!(first.as_str(), "$PYTHON" | "${PYTHON}") || is_python_runner(first);
    if !python {
        return None;
    }
    if !config.shell {
        return Some(config.clone());
    }
    let shell_only = ["|", "||", "&&", ";", "&", ">", ">>", "<", "2>", "2>&1"];
    let plain = !words.iter().any(|word| shell_only.contains(&word.as_str()))
        && !line.contains(['`', '\n', '\r'])
        && !line.contains("$(");
    plain.then(|| RunConfig {
        shell: false,
        ..config.clone()
    })
}

/// The process `config` starts in `context`. The result's `env` holds only
/// the configuration's own variables; whoever starts the process applies
/// `toolchain.environment` first.
///
/// Reads the disk only to find the interpreter, and only when the command
/// asks for it (`$PYTHON`, or a bare `python`/`python3`).
pub fn resolve(
    config: &RunConfig,
    context: &RunContext,
    toolchain: &Toolchain,
) -> Result<Spawn, Unresolved> {
    let values = Values::new(context, toolchain);
    if config.shell {
        return resolve_in_shell(config, context, &values);
    }
    let mut typed = split(&config.command)?;
    typed.extend(split(&config.args)?);
    let from_python_var = matches!(
        typed.first().map(String::as_str),
        Some("$PYTHON" | "${PYTHON}")
    );
    let mut words = Vec::with_capacity(typed.len());
    for word in &typed {
        words.push(values.substitute(word)?);
    }
    let cwd = values.substitute(config.cwd.trim())?;
    let cwd = match cwd.is_empty() {
        true => context.checkout.clone(),
        false if Path::new(&cwd).is_absolute() => clean_path(Path::new(&cwd)),
        false => clean_path(&context.checkout.join(cwd)),
    };
    let mut words = words.into_iter();
    let mut command = words.next().filter(|command| !command.is_empty());
    let mut explicit_interpreter = None;
    if command.as_deref().is_some_and(is_bare_python) {
        // The venv's interpreter is all `activate` amounts to for Python.
        command = values.python().or(command);
    } else if !from_python_var {
        if let Some(explicit) = command.as_deref() {
            if explicit.contains(['/', '\\']) && is_python_runner(explicit) {
                let resolved = resolve_interpreter_path(explicit, &cwd);
                explicit_interpreter = Some(PathBuf::from(&resolved));
                command = Some(resolved);
            }
        }
    }
    let command = command.ok_or(Unresolved::Empty)?;
    let mut env = Vec::new();
    for (key, value) in parse_environment(&config.env) {
        env.push((key, values.substitute(&value)?));
    }
    if let Some(interpreter) = explicit_interpreter {
        apply_interpreter_environment(&interpreter, &mut env, toolchain);
    }
    Ok(Spawn {
        label: config.label(),
        command,
        args: words.collect(),
        cwd,
        env,
    })
}

/// The shell a shell configuration runs in: the user's login shell, so the
/// command sees the PATH a terminal would.
fn user_shell() -> String {
    std::env::var("SHELL")
        .ok()
        .filter(|shell| !shell.trim().is_empty())
        .unwrap_or_else(|| "/bin/sh".to_owned())
}

/// A configuration run as `$SHELL -lc '<command> <args>'`. The command line
/// is left as typed; the variables it uses become environment variables of
/// the same names for the shell to expand.
fn resolve_in_shell(
    config: &RunConfig,
    context: &RunContext,
    values: &Values,
) -> Result<Spawn, Unresolved> {
    let line = [config.command.trim(), config.args.trim()]
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    if line.is_empty() {
        return Err(Unresolved::Empty);
    }
    let mut env = Vec::new();
    for variable in variables_used(config) {
        let value = values.substitute(&format!("${{{}}}", variable.name()))?;
        env.push((variable.name().to_owned(), value));
    }
    let cwd = values.substitute(config.cwd.trim())?;
    let cwd = match cwd.is_empty() {
        true => context.checkout.clone(),
        false if Path::new(&cwd).is_absolute() => clean_path(Path::new(&cwd)),
        false => clean_path(&context.checkout.join(cwd)),
    };
    for (key, value) in parse_environment(&config.env) {
        env.push((key, values.substitute(&value)?));
    }
    if let Some(raw_first) = shlex::split(&line).and_then(|words| words.into_iter().next()) {
        if !matches!(raw_first.as_str(), "$PYTHON" | "${PYTHON}") {
            if let Ok(first) = values.substitute(&raw_first) {
                if first.contains(['/', '\\']) && is_python_runner(&first) {
                    let resolved = resolve_interpreter_path(&first, &cwd);
                    apply_interpreter_environment(
                        Path::new(&resolved),
                        &mut env,
                        values.toolchain(),
                    );
                }
            }
        }
    }
    Ok(Spawn {
        label: config.label(),
        command: user_shell(),
        args: vec!["-lc".to_owned(), line],
        cwd,
        env,
    })
}

/// The variables `config` uses anywhere, in the order they first appear,
/// for a settings pane that wants to say what a configuration depends on.
pub fn variables_used(config: &RunConfig) -> Vec<Variable> {
    let mut found = Vec::new();
    for line in [&config.command, &config.args] {
        if config.shell {
            used(line, &mut found);
            continue;
        }
        for word in shlex::split(line).unwrap_or_default() {
            used(&word, &mut found);
        }
    }
    used(&config.cwd, &mut found);
    for (_, value) in parse_environment(&config.env) {
        used(&value, &mut found);
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(command: &str) -> RunConfig {
        RunConfig {
            name: "Serve".into(),
            command: command.into(),
            ..RunConfig::default()
        }
    }

    fn context() -> RunContext {
        RunContext {
            checkout: "/work/tree".into(),
            project: "/work/project".into(),
            file: Some("/work/tree/my app/main.py".into()),
            symbol: Some("TestOrders::test_post".into()),
            row: Some(3),
            column: Some(1),
            selected_text: None,
        }
    }

    fn words(command: &str) -> Result<Vec<String>, Unresolved> {
        resolve(&config(command), &context(), &Toolchain::default()).map(|spawn| {
            let mut words = vec![spawn.command];
            words.extend(spawn.args);
            words
        })
    }

    #[test]
    fn a_shell_configuration_runs_in_the_shell_with_its_variables_in_the_environment() {
        let piped = RunConfig {
            command: "pytest -k \"$SYMBOL\" | tee out.log".into(),
            cwd: "backend".into(),
            env: "DEBUG=1".into(),
            shell: true,
            ..config("")
        };
        let spawn = resolve(&piped, &context(), &Toolchain::default()).unwrap();
        assert_eq!(spawn.args[0], "-lc");
        assert_eq!(spawn.args[1], "pytest -k \"$SYMBOL\" | tee out.log");
        assert_eq!(spawn.cwd, PathBuf::from("/work/tree/backend"));
        assert_eq!(
            spawn.env,
            [
                ("SYMBOL".to_owned(), "TestOrders::test_post".to_owned()),
                ("DEBUG".to_owned(), "1".to_owned()),
            ]
        );
        let empty = RunConfig {
            shell: true,
            ..config("  ")
        };
        assert_eq!(
            resolve(&empty, &context(), &Toolchain::default()).unwrap_err(),
            Unresolved::Empty
        );
        // Shell variables the app does not know are left to the shell.
        let home = RunConfig {
            shell: true,
            ..config("ls $HOME")
        };
        let spawn = resolve(&home, &context(), &Toolchain::default()).unwrap();
        assert!(spawn.env.is_empty());
    }

    #[test]
    fn command_lines_are_split_by_shell_rules_then_filled_in() {
        let cases: [(&str, &[&str]); 12] = [
            ("npm run dev", &["npm", "run", "dev"]),
            ("  make   -j4  ", &["make", "-j4"]),
            ("echo 'a b' \"c d\" e\\ f", &["echo", "a b", "c d", "e f"]),
            ("echo \"it's\" ''", &["echo", "it's", ""]),
            // A path with spaces is one argument without any quoting.
            (
                "node $FILE --x",
                &["node", "/work/tree/my app/main.py", "--x"],
            ),
            ("node \"$FILE\"", &["node", "/work/tree/my app/main.py"]),
            (
                "cat $FILE_DIR/out.txt",
                &["cat", "/work/tree/my app/out.txt"],
            ),
            (
                "pytest ${RELATIVE_FILE}::$SYMBOL",
                &["pytest", "my app/main.py::TestOrders::test_post"],
            ),
            ("echo $$HOME $$$ROW", &["echo", "$HOME", "$3"]),
            ("awk '{print $1}' $HOME", &["awk", "{print $1}", "$HOME"]),
            ("$CHECKOUT/bin/tool", &["/work/tree/bin/tool"]),
            (
                "sh -c 'cd $CHECKOUT && ls'",
                &["sh", "-c", "cd /work/tree && ls"],
            ),
        ];
        for (typed, expected) in cases {
            let expected: Vec<String> = expected.iter().map(|word| word.to_string()).collect();
            assert_eq!(words(typed), Ok(expected), "{typed}");
        }
    }

    #[test]
    fn what_cannot_run_says_why() {
        let cases = [
            ("", Unresolved::Empty),
            ("   ", Unresolved::Empty),
            ("''", Unresolved::Empty),
            ("echo 'open", Unresolved::Unbalanced),
            ("echo \"open", Unresolved::Unbalanced),
            (
                "echo $SELECTED_TEXT",
                Unresolved::Needs(Variable::SelectedText),
            ),
            ("$PYTHON x.py", Unresolved::Needs(Variable::Python)),
        ];
        for (typed, expected) in cases {
            assert_eq!(words(typed), Err(expected), "{typed}");
        }
        let unfocused = RunContext::new("/work/tree", "/work/tree");
        let run_file = config("node $FILE");
        assert_eq!(
            resolve(&run_file, &unfocused, &Toolchain::default()),
            Err(Unresolved::Needs(Variable::File))
        );
        assert_eq!(
            Unresolved::Needs(Variable::File).to_string(),
            "No file is focused."
        );
    }

    #[test]
    fn arguments_follow_the_command_and_the_name_is_the_label() {
        let mut serve = config("npm run");
        serve.args = "dev -- --port 3000 '$FILE_NAME'".into();
        let spawn = resolve(&serve, &context(), &Toolchain::default()).unwrap();
        assert_eq!(spawn.label, "Serve");
        assert_eq!(spawn.command, "npm");
        assert_eq!(
            spawn.args,
            ["run", "dev", "--", "--port", "3000", "main.py"]
        );
        serve.name = "  ".into();
        let spawn = resolve(&serve, &context(), &Toolchain::default()).unwrap();
        assert_eq!(spawn.label, "npm run dev -- --port 3000 '$FILE_NAME'");
    }

    #[test]
    fn the_working_directory_is_the_checkout_unless_set() {
        let cases = [
            ("", "/work/tree"),
            ("  ", "/work/tree"),
            ("web", "/work/tree/web"),
            ("web/app", "/work/tree/web/app"),
            ("/srv/else", "/srv/else"),
            ("$FILE_DIR", "/work/tree/my app"),
            ("$PROJECT/web", "/work/project/web"),
        ];
        for (cwd, expected) in cases {
            let mut serve = config("npm start");
            serve.cwd = cwd.into();
            let spawn = resolve(&serve, &context(), &Toolchain::default()).unwrap();
            assert_eq!(spawn.cwd, PathBuf::from(expected), "{cwd:?}");
        }
        let mut serve = config("npm start");
        serve.cwd = "$SELECTED_TEXT".into();
        assert_eq!(
            resolve(&serve, &context(), &Toolchain::default()),
            Err(Unresolved::Needs(Variable::SelectedText))
        );
    }

    #[test]
    fn only_the_configurations_own_variables_are_in_the_environment() {
        let mut serve = config("npm start");
        serve.env =
            "# local\nexport MODE=dev\nROOT=$CHECKOUT/data\nQUOTED=\"a b\"\nnot a line\nMODE=test"
                .into();
        let toolchain = Toolchain {
            environment: vec![("FROM_SETUP".into(), "1".into())],
            ..Toolchain::default()
        };
        let spawn = resolve(&serve, &context(), &toolchain).unwrap();
        assert_eq!(
            spawn.env,
            [
                ("ROOT".to_owned(), "/work/tree/data".to_owned()),
                ("QUOTED".to_owned(), "a b".to_owned()),
                ("MODE".to_owned(), "test".to_owned()),
            ]
        );
    }

    #[test]
    fn a_bare_python_is_the_checkouts_interpreter() {
        let root = tempfile::tempdir().unwrap();
        let python = root.path().join(".venv/bin/python");
        std::fs::create_dir_all(python.parent().unwrap()).unwrap();
        std::fs::write(&python, "").unwrap();
        let with_venv = Toolchain {
            venv: Some(root.path().join(".venv")),
            ..Toolchain::default()
        };
        let interpreter = python.to_string_lossy().into_owned();
        let cases = [
            ("python manage.py runserver", interpreter.as_str()),
            ("python3 -m http.server", interpreter.as_str()),
            ("$PYTHON -V", interpreter.as_str()),
            // Only the exact bare names: the user chose these on purpose.
            ("python3.11 x.py", "python3.11"),
            ("/usr/bin/python3 x.py", "/usr/bin/python3"),
            ("./python x.py", "/work/tree/python"),
            ("pythonw x.py", "pythonw"),
        ];
        for (typed, expected) in cases {
            let spawn = resolve(&config(typed), &context(), &with_venv).unwrap();
            assert_eq!(spawn.command, expected, "{typed}");
        }
        // Only the program is replaced, never an argument.
        let spawn = resolve(&config("env python x.py"), &context(), &with_venv).unwrap();
        assert_eq!(
            (spawn.command.as_str(), spawn.args[0].as_str()),
            ("env", "python")
        );
        // With no interpreter known the name is left for the path to find.
        let spawn = resolve(&config("python x.py"), &context(), &Toolchain::default()).unwrap();
        assert_eq!(spawn.command, "python");
    }

    #[test]
    fn the_variables_a_configuration_uses_are_listed() {
        let mut serve = config("$PYTHON -m pytest '$RELATIVE_FILE' $$ROW");
        serve.args = "-k $SYMBOL".into();
        serve.cwd = "$FILE_DIR".into();
        serve.env = "WHERE=$CHECKOUT\nPY=$PYTHON".into();
        assert_eq!(
            variables_used(&serve),
            [
                Variable::Python,
                Variable::RelativeFile,
                Variable::Symbol,
                Variable::FileDir,
                Variable::Checkout,
            ]
        );
        assert!(variables_used(&config("npm start")).is_empty());
    }

    #[test]
    fn explicit_interpreter_paths_resolve_against_the_actions_working_directory() {
        let root = tempfile::tempdir().unwrap();
        let project_venv = root.path().join(".venv");
        let project_python = project_venv.join("bin/python");
        std::fs::create_dir_all(project_python.parent().unwrap()).unwrap();
        std::fs::write(&project_python, "").unwrap();
        let toolchain = Toolchain {
            venv: Some(project_venv),
            ..Toolchain::default()
        };

        // Checkout root: relative paths (with or without ./) resolve against checkout.
        let mut flask = config("./venv3.14/bin/python -m flask run --host=0.0.0.0 --port=5000");
        flask.env = "FLASK_APP=app.py\nFLASK_DEBUG=0".into();
        let spawn = resolve(&flask, &context(), &toolchain).unwrap();
        assert_eq!(spawn.command, "/work/tree/venv3.14/bin/python");
        assert_eq!(
            spawn.args,
            ["-m", "flask", "run", "--host=0.0.0.0", "--port=5000"]
        );
        assert_eq!(spawn.cwd, PathBuf::from("/work/tree"));

        let no_dot = config("venv3.14/bin/python -m my_module --flag 1");
        let spawn = resolve(&no_dot, &context(), &toolchain).unwrap();
        assert_eq!(spawn.command, "/work/tree/venv3.14/bin/python");
        assert_eq!(spawn.args, ["-m", "my_module", "--flag", "1"]);

        // Custom working directory: resolved against that folder, not SOCode's cwd.
        let mut custom_cwd = config("./venv3.14/bin/python app.py --port 8080");
        custom_cwd.cwd = "backend".into();
        let spawn = resolve(&custom_cwd, &context(), &toolchain).unwrap();
        assert_eq!(spawn.command, "/work/tree/backend/venv3.14/bin/python");
        assert_eq!(spawn.cwd, PathBuf::from("/work/tree/backend"));
        assert_eq!(spawn.args, ["app.py", "--port", "8080"]);

        // Parent traversal cleans lexically without touching disk.
        let mut parent = config("../venv3.14/bin/python -m pytest -q");
        parent.cwd = "backend/api".into();
        let spawn = resolve(&parent, &context(), &toolchain).unwrap();
        assert_eq!(spawn.command, "/work/tree/backend/venv3.14/bin/python");
        assert_eq!(spawn.args, ["-m", "pytest", "-q"]);

        // Absolute paths stay absolute and win over project .venv.
        let abs = config("/opt/envs/venv3.14/bin/python3.14 app.py");
        let spawn = resolve(&abs, &context(), &toolchain).unwrap();
        assert_eq!(spawn.command, "/opt/envs/venv3.14/bin/python3.14");

        let win = config("'C:\\envs\\venv3.14\\Scripts\\python.exe' app.py");
        let spawn = resolve(&win, &context(), &toolchain).unwrap();
        assert_eq!(spawn.command, "C:\\envs\\venv3.14\\Scripts\\python.exe");

        // Paths with spaces stay a single resolved command.
        let spaced_ctx = RunContext::new("/work/my project", "/work/my project");
        let spaced = config("\"./my venv 3.14/bin/python\" -m flask run");
        let spawn = resolve(&spaced, &spaced_ctx, &toolchain).unwrap();
        assert_eq!(spawn.command, "/work/my project/my venv 3.14/bin/python");
        assert_eq!(spawn.args, ["-m", "flask", "run"]);
    }

    #[cfg(unix)]
    #[test]
    fn resolving_a_venv_interpreter_does_not_follow_its_symlink() {
        let root = tempfile::tempdir().unwrap();
        let real_bin = root.path().join("system/python3.14");
        std::fs::create_dir_all(real_bin.parent().unwrap()).unwrap();
        std::fs::write(&real_bin, "#!/bin/sh\n").unwrap();

        let venv_bin = root.path().join("project/venv3.14/bin");
        std::fs::create_dir_all(&venv_bin).unwrap();
        let link = venv_bin.join("python");
        std::os::unix::fs::symlink(&real_bin, &link).unwrap();

        let project = root.path().join("project");
        let ctx = RunContext::new(&project, &project);
        let spawn = resolve(
            &config("./venv3.14/bin/python -m flask run"),
            &ctx,
            &Toolchain::default(),
        )
        .unwrap();
        assert_eq!(
            PathBuf::from(&spawn.command),
            project.join("venv3.14/bin/python"),
            "must preserve the venv symlink instead of canonicalizing to system python"
        );
    }

    #[test]
    fn python_command_detection_handles_versions_and_windows_layouts() {
        for valid in [
            "python",
            "python3",
            "python3.14",
            "pythonw",
            "python.exe",
            "PYTHON.EXE",
            "./venv3.14/bin/python",
            "venv3.14/bin/python3.14",
            "C:\\venv3.14\\Scripts\\python.exe",
            "venv\\Scripts\\pythonw.exe",
        ] {
            assert!(is_python_command(valid), "{valid}");
        }
        for invalid in [
            "python3-config",
            "pythonista",
            "flask",
            "node",
            "/usr/bin/env",
            "pytest",
        ] {
            assert!(!is_python_command(invalid), "{invalid}");
        }
        assert!(is_python_runner("./venv3.14/bin/pytest"));
        assert!(is_python_runner("py.test"));
    }

    #[test]
    fn non_ascii_command_names_do_not_panic_or_match_python() {
        // Multi-byte characters straddling `len - 4` and byte 6.
        assert!(!"abşcde".is_char_boundary("abşcde".len() - 4));
        assert!(!"a─bc".is_char_boundary("a─bc".len() - 4));
        assert!(!"pythoş".is_char_boundary(6));
        assert!(!"pyth─a".is_char_boundary(6));

        for (command, expected_name) in [
            ("./abşcde", "abşcde"),
            ("./a─bc", "a─bc"),
            ("ş.exe", "ş"),
            ("./aş.EXE", "aş"),
            ("./ş", "ş"),
            ("./pythoş", "pythoş"),
            ("./pythoş.exe", "pythoş"),
            ("C:\\dir\\ş.ExE", "ş"),
        ] {
            assert_eq!(command_file_name(command), expected_name, "{command}");
        }

        for command in [
            "./abşcde",
            "abşcde",
            "./a─bc",
            "ş.exe",
            "./aş.EXE",
            "./ş",
            "pythoş",
            "./pythoş",
            "./pythoş.exe",
            "pythoş3",
            "pyth─a",
            "pythonş",
            "python3.ş",
        ] {
            assert!(!is_python_command(command), "{command}");
            assert!(!is_python_runner(command), "{command}");
            let spawn = resolve(&config(command), &context(), &Toolchain::default()).unwrap();
            assert_eq!(spawn.command, command, "{command}");
            assert!(debuggable_python(&config(command)).is_none(), "{command}");
            let shell_config = RunConfig {
                shell: true,
                ..config(command)
            };
            assert!(debuggable_python(&shell_config).is_none(), "{command}");
        }

        // Mixed-case `.exe` / interpreter names and non-ASCII parent folders still match.
        for valid in ["./ş/bin/python", "Python3.14.EXE", "PYTHONW.exe"] {
            assert!(is_python_command(valid), "{valid}");
        }
    }

    #[test]
    fn explicit_venv_action_preserves_env_and_isolates_virtual_env() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path();
        let action_venv = project.join("venv3.14");
        let project_venv = project.join(".venv");
        std::fs::create_dir_all(action_venv.join("bin")).unwrap();
        std::fs::write(action_venv.join("pyvenv.cfg"), "version = 3.14.0\n").unwrap();
        std::fs::write(action_venv.join("bin/python"), "").unwrap();
        std::fs::create_dir_all(project_venv.join("bin")).unwrap();
        std::fs::write(project_venv.join("pyvenv.cfg"), "version = 3.12.0\n").unwrap();
        std::fs::write(project_venv.join("bin/python"), "").unwrap();

        let search_path = std::env::join_paths([
            project_venv.join("bin"),
            PathBuf::from("/usr/local/bin"),
            PathBuf::from("/usr/bin"),
        ])
        .unwrap()
        .to_string_lossy()
        .into_owned();
        let toolchain = Toolchain {
            venv: Some(project_venv.clone()),
            search_path: search_path.clone(),
            ..Toolchain::default()
        };
        let ctx = RunContext::new(project, project);

        let mut flask = config("./venv3.14/bin/python -m flask run --host=0.0.0.0 --port=5000");
        flask.env = "FLASK_APP=hydra_aziz.py\nFLASK_ENV=development\nFLASK_DEBUG=0".into();
        let spawn = resolve(&flask, &ctx, &toolchain).unwrap();
        assert_eq!(
            PathBuf::from(&spawn.command),
            action_venv.join("bin/python")
        );
        assert_eq!(
            spawn.args,
            ["-m", "flask", "run", "--host=0.0.0.0", "--port=5000"]
        );
        let env_map: std::collections::HashMap<_, _> = spawn.env.into_iter().collect();
        assert_eq!(env_map["FLASK_APP"], "hydra_aziz.py");
        assert_eq!(env_map["FLASK_ENV"], "development");
        assert_eq!(env_map["FLASK_DEBUG"], "0");
        assert_eq!(
            PathBuf::from(&env_map["VIRTUAL_ENV"]),
            action_venv,
            "VIRTUAL_ENV should point at the action's venv"
        );
        let path_entries: Vec<PathBuf> = std::env::split_paths(&env_map["PATH"]).collect();
        assert_eq!(path_entries.first(), Some(&action_venv.join("bin")));
        assert!(
            !path_entries.contains(&project_venv.join("bin")),
            "an unrelated project venv bin must not stay on PATH: {path_entries:?}"
        );

        // User-supplied VIRTUAL_ENV and PATH are never overridden.
        let mut custom = config("./venv3.14/bin/python app.py");
        custom.env = "VIRTUAL_ENV=/custom/env\nPATH=/custom/bin:/usr/bin".into();
        let custom_spawn = resolve(&custom, &ctx, &toolchain).unwrap();
        let custom_env: std::collections::HashMap<_, _> = custom_spawn.env.into_iter().collect();
        assert_eq!(custom_env["VIRTUAL_ENV"], "/custom/env");
        assert_eq!(custom_env["PATH"], "/custom/bin:/usr/bin");

        // Another action without an explicit venv does not inherit venv3.14.
        let other = config("$PYTHON -m pytest");
        let other_spawn = resolve(&other, &ctx, &toolchain).unwrap();
        assert_eq!(
            PathBuf::from(&other_spawn.command),
            project_venv.join("bin/python")
        );
        assert!(
            other_spawn.env.is_empty(),
            "other actions must not be affected by venv3.14: {:?}",
            other_spawn.env
        );
    }

    #[test]
    fn debuggable_python_accepts_explicit_venvs_and_rejects_shell_syntax() {
        let shell = |command: &str| RunConfig {
            command: command.into(),
            shell: true,
            ..RunConfig::default()
        };
        for valid in [
            "./venv3.14/bin/python -m flask run --host=0.0.0.0 --port=5000",
            "\"./my venv/bin/python\" app.py",
            "'venv3.14\\Scripts\\python.exe' -m my_module",
            "./venv3.14/bin/pytest -q",
            "$PYTHON -m pytest",
            "${PYTHON} app.py",
            "python3.14 app.py",
        ] {
            let plain = debuggable_python(&shell(valid)).expect(valid);
            assert!(!plain.shell, "{valid}");
        }
        for rejected in [
            "python3-config --includes",
            "./venv3.14/bin/python app.py | tee out.log",
            "./venv3.14/bin/python app.py && echo done",
            "./venv3.14/bin/python $(echo app.py)",
            "./venv3.14/bin/python app.py\necho done",
            "npm run dev",
        ] {
            assert!(debuggable_python(&shell(rejected)).is_none(), "{rejected}");
        }
    }
}
