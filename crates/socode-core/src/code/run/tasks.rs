//! The tasks offered without the user defining anything: run this file,
//! run this test. Each language has a small provider that knows its
//! commands; the UI only finds the places in a file (`Runnable`) and asks
//! here what they run.
//!
//! A task is an ordinary `RunConfig` whose id starts with `builtin:`. It
//! names its file from the checkout and its interpreter as `$PYTHON`, so a
//! remembered task repeats the same target in any checkout of the project.
use super::config::{RunConfig, TestRunner, BUILTIN_PREFIX};
use super::variables::{module_path, RunContext};
use std::path::{Path, PathBuf};

/// What a run marker in the gutter stands on. The UI crate finds these
/// with tree-sitter by the rules in docs/native/code.md §3 and knows
/// nothing about commands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RunnableKind {
    /// A function or method whose name starts with `test`.
    PythonTestFunction,
    /// A class of tests: named `Test...` or derived from a `...TestCase`.
    PythonTestClass,
    /// A top-level `if __name__ == "__main__":`.
    PythonMain,
    /// `func TestXxx(t *testing.T)` in a `_test.go` file.
    GoTest,
    /// `func main()` in `package main`.
    GoMain,
    /// A function under `#[test]`.
    RustTest,
    /// `fn main()` at the top level.
    RustMain,
    /// A `test(...)` or `it(...)` call with a literal name, in a JavaScript
    /// or TypeScript test file.
    JsTest,
    /// A `describe(...)` call with a literal name.
    JsSuite,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runnable {
    pub kind: RunnableKind,
    /// The function or class name; the file's name for a main block.
    pub name: String,
    /// The classes around it, outermost first and joined with `::`
    /// (`TestOrders`, `Outer::Inner`). For Rust, the modules around a test;
    /// for JavaScript, the names of the `describe` calls around it, joined
    /// with `JS_SUITE_SEPARATOR` since such a name is free text.
    pub class_name: Option<String>,
    /// The line the marker is drawn on, from 0. Not used for the command.
    pub row: u32,
}

/// What joins the suite names in a JavaScript runnable's `class_name`: a
/// character no test title holds.
pub const JS_SUITE_SEPARATOR: char = '\u{1f}';

/// Whether the JavaScript test runners collect `path` by their default
/// rules: `*.test.*` and `*.spec.*` files, and anything under `__tests__`.
pub fn is_js_test_file(path: &Path) -> bool {
    let script = (path.extension().and_then(|extension| extension.to_str()))
        .is_some_and(|extension| JS_EXTENSIONS.contains(&extension));
    if !script {
        return false;
    }
    let named = (path.file_stem().and_then(|stem| stem.to_str()))
        .is_some_and(|stem| stem.ends_with(".test") || stem.ends_with(".spec"));
    named
        || path.parent().is_some_and(|folder| {
            folder
                .components()
                .any(|part| part.as_os_str() == "__tests__")
        })
}

/// Whether `go test` compiles `path`: a `_test.go` file.
pub fn is_go_test_file(path: &Path) -> bool {
    (path.file_name().and_then(|name| name.to_str())).is_some_and(|name| name.ends_with("_test.go"))
}

/// Whether pytest's default rules collect `path`: `test_*.py` or `*_test.py`.
pub fn is_python_test_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    name.strip_suffix(".py")
        .is_some_and(|stem| stem.starts_with("test_") || stem.ends_with("_test"))
}

/// The focused file, as the providers need it.
struct Target<'a> {
    checkout: &'a Path,
    file: PathBuf,
    /// From the checkout, or absolute for a file outside it.
    relative: String,
    name: String,
    /// The file's folder as a configuration's `cwd`.
    folder: String,
    symbol: Option<&'a str>,
    runner: TestRunner,
}

const JS_EXTENSIONS: &[&str] = &["js", "mjs", "cjs", "jsx", "ts", "mts", "cts", "tsx"];

struct Provider {
    language: &'static str,
    extensions: &'static [&'static str],
    /// Whole file names the provider takes whatever their extension.
    names: &'static [&'static str],
    /// The tasks for the file, the most specific first.
    file_tasks: fn(&Target) -> Vec<RunConfig>,
    runnable_tasks: fn(&Runnable, &Target) -> Vec<RunConfig>,
}

const PROVIDERS: &[Provider] = &[
    Provider {
        language: "python",
        extensions: &["py"],
        names: &[],
        file_tasks: python_file_tasks,
        runnable_tasks: python_runnable_tasks,
    },
    Provider {
        language: "go",
        extensions: &["go"],
        names: &[],
        file_tasks: go_file_tasks,
        runnable_tasks: go_runnable_tasks,
    },
    Provider {
        language: "rust",
        extensions: &["rs"],
        names: &[],
        file_tasks: rust_file_tasks,
        runnable_tasks: rust_runnable_tasks,
    },
    Provider {
        language: "javascript",
        extensions: JS_EXTENSIONS,
        names: &[],
        file_tasks: javascript_file_tasks,
        runnable_tasks: javascript_runnable_tasks,
    },
    // A component is not run by itself: its package's scripts are.
    Provider {
        language: "vue",
        extensions: &["vue"],
        names: &[],
        file_tasks: |target| package_tasks(target, COMPONENT_SCRIPTS),
        runnable_tasks: |_, _| Vec::new(),
    },
    Provider {
        language: "node",
        extensions: &[],
        names: &["package.json"],
        file_tasks: |target| package_tasks(target, &[]),
        runnable_tasks: |_, _| Vec::new(),
    },
];

/// One word of a command line that must come out exactly as `text`:
/// quoted for the splitting, and with its dollar signs doubled so that a
/// file called `$FILE.py` is not taken for a variable.
pub(crate) fn literal(text: &str) -> String {
    let quoted = match shlex::try_quote(text) {
        Ok(quoted) => quoted.into_owned(),
        Err(_) => text.to_owned(),
    };
    quoted.replace('$', "$$")
}

/// `folder` as a configuration's `cwd`: empty for the checkout itself.
fn cwd_of(folder: &Path, checkout: &Path) -> String {
    let folder = folder.strip_prefix(checkout).unwrap_or(folder);
    folder.to_string_lossy().replace('$', "$$")
}

fn task(provider: &str, kind: &str, target: &str, name: String, command: String) -> RunConfig {
    RunConfig {
        id: format!("{BUILTIN_PREFIX}{provider}:{kind}:{target}"),
        name,
        command,
        ..RunConfig::default()
    }
}

fn in_folder(mut config: RunConfig, cwd: String) -> RunConfig {
    config.cwd = cwd;
    config
}

fn with_target<T>(
    context: &RunContext,
    runner: TestRunner,
    run: impl FnOnce(&Provider, &Target) -> Vec<T>,
) -> Vec<T> {
    let Some(file) = context.absolute_file() else {
        return Vec::new();
    };
    let extension = file.extension().and_then(|extension| extension.to_str());
    let file_name = file.file_name().and_then(|name| name.to_str());
    let takes = |provider: &&Provider| {
        file_name.is_some_and(|name| provider.names.contains(&name))
            || extension.is_some_and(|found| provider.extensions.contains(&found))
    };
    // A file's whole name decides before its extension does.
    let by_name =
        |provider: &&Provider| file_name.is_some_and(|name| provider.names.contains(&name));
    let Some(provider) = (PROVIDERS.iter().find(by_name)).or_else(|| PROVIDERS.iter().find(takes))
    else {
        return Vec::new();
    };
    let (Some(name), Some(folder), Some(relative)) =
        (file.file_name(), file.parent(), context.relative_file())
    else {
        return Vec::new();
    };
    let target = Target {
        checkout: &context.checkout,
        relative: relative.to_string_lossy().into_owned(),
        name: name.to_string_lossy().into_owned(),
        folder: cwd_of(folder, &context.checkout),
        symbol: context
            .symbol
            .as_deref()
            .filter(|symbol| !symbol.is_empty()),
        runner,
        file,
    };
    run(provider, &target)
}

/// The tasks for the focused file, the most specific first: the test at
/// the caret, the test file, the file itself, the file as a module. Empty
/// with no focused file or one of a language without a provider.
///
/// Looks for `__init__.py` files on disk for Python; nothing else is read.
pub fn builtin_tasks(context: &RunContext, runner: TestRunner) -> Vec<RunConfig> {
    with_target(context, runner, |provider, target| {
        (provider.file_tasks)(target)
    })
}

/// What a run marker runs, the first being what a click starts and the
/// rest its menu. `context.file` is the file the marker is in. Empty when
/// the kind does not belong to the file's language or the project's test
/// runner cannot address it.
pub fn runnable_tasks(
    runnable: &Runnable,
    context: &RunContext,
    runner: TestRunner,
) -> Vec<RunConfig> {
    with_target(context, runner, |provider, target| {
        (provider.runnable_tasks)(runnable, target)
    })
}

/// The languages that have built-in tasks, for a settings pane.
pub fn task_languages() -> Vec<&'static str> {
    PROVIDERS.iter().map(|provider| provider.language).collect()
}

// Python

/// One test target: the whole file, a class, or a function (in a class).
fn python_test(target: &Target, class: Option<&str>, function: Option<&str>) -> Option<RunConfig> {
    let parts: Vec<&str> = class.into_iter().chain(function).collect();
    match target.runner {
        TestRunner::Pytest => {
            let mut node = target.relative.clone();
            for part in &parts {
                node.push_str("::");
                node.push_str(part);
            }
            let shown = match parts.is_empty() {
                true => target.name.clone(),
                false => parts.join("::"),
            };
            Some(task(
                "python",
                "pytest",
                &node,
                format!("pytest {shown}"),
                format!("$PYTHON -m pytest {}", literal(&node)),
            ))
        }
        TestRunner::Unittest => {
            // unittest has no way to name a function outside a class.
            if function.is_some() && class.is_none() {
                return None;
            }
            let Some(module) = module_path(&target.file, target.checkout) else {
                // A file that is no importable module can still be loaded
                // by path, though only whole.
                return parts.is_empty().then(|| {
                    task(
                        "python",
                        "unittest",
                        &target.relative,
                        format!("unittest {}", target.name),
                        format!("$PYTHON -m unittest {}", literal(&target.relative)),
                    )
                });
            };
            let mut name = module.module.clone();
            for part in &parts {
                name.push('.');
                name.push_str(&part.replace("::", "."));
            }
            let shown = match parts.is_empty() {
                true => target.name.clone(),
                false => parts.join(".").replace("::", "."),
            };
            Some(in_folder(
                task(
                    "python",
                    "unittest",
                    &name,
                    format!("unittest {shown}"),
                    format!("$PYTHON -m unittest {}", literal(&name)),
                ),
                cwd_of(&module.root, target.checkout),
            ))
        }
    }
}

fn python_run(target: &Target) -> Vec<RunConfig> {
    let mut tasks = vec![task(
        "python",
        "file",
        &target.relative,
        format!("Run {}", target.name),
        format!("$PYTHON {}", literal(&target.relative)),
    )];
    let in_package = target
        .file
        .parent()
        .is_some_and(|folder| folder.join("__init__.py").is_file());
    let module = module_path(&target.file, target.checkout).filter(|_| in_package);
    if let Some(module) = module {
        tasks.push(in_folder(
            task(
                "python",
                "module",
                &module.module,
                format!("Run module {}", module.module),
                format!("$PYTHON -m {}", literal(&module.module)),
            ),
            cwd_of(&module.root, target.checkout),
        ));
    }
    tasks
}

/// The test the caret's symbol names, if it names one.
fn python_symbol(symbol: &str) -> Option<Runnable> {
    let (class_name, name) = match symbol.rsplit_once("::") {
        Some((classes, name)) => (Some(classes.to_owned()), name),
        None => (None, symbol),
    };
    let kind = if name.starts_with("test") {
        RunnableKind::PythonTestFunction
    } else if name.starts_with("Test") {
        RunnableKind::PythonTestClass
    } else {
        return None;
    };
    Some(Runnable {
        kind,
        name: name.to_owned(),
        class_name,
        row: 0,
    })
}

fn python_file_tasks(target: &Target) -> Vec<RunConfig> {
    let mut tasks = Vec::new();
    if is_python_test_file(&target.file) {
        if let Some(runnable) = target.symbol.and_then(python_symbol) {
            tasks.extend(python_runnable_tasks(&runnable, target));
        }
        tasks.extend(python_test(target, None, None));
    }
    tasks.extend(python_run(target));
    tasks
}

fn python_runnable_tasks(runnable: &Runnable, target: &Target) -> Vec<RunConfig> {
    let outer = runnable
        .class_name
        .as_deref()
        .filter(|name| !name.is_empty());
    match runnable.kind {
        RunnableKind::PythonTestFunction => python_test(target, outer, Some(&runnable.name))
            .into_iter()
            .collect(),
        RunnableKind::PythonTestClass => {
            let class = match outer {
                Some(outer) => format!("{outer}::{}", runnable.name),
                None => runnable.name.clone(),
            };
            python_test(target, Some(&class), None)
                .into_iter()
                .collect()
        }
        RunnableKind::PythonMain => python_run(target),
        _ => Vec::new(),
    }
}

// Go: commands run in the file's folder, which is its package.

fn shown_folder<'a>(target: &'a Target) -> &'a str {
    match target.folder.is_empty() {
        true => ".",
        false => &target.folder,
    }
}

fn go_test(target: &Target, name: Option<&str>) -> RunConfig {
    let config = match name {
        Some(name) => task(
            "go",
            "test",
            &format!("{}:{name}", target.folder),
            format!("go test {name}"),
            format!("go test -run {} .", literal(&format!("^{name}$"))),
        ),
        None => task(
            "go",
            "test",
            &target.folder,
            format!("go test {}", shown_folder(target)),
            "go test .".into(),
        ),
    };
    in_folder(config, target.folder.clone())
}

fn go_run(target: &Target) -> RunConfig {
    in_folder(
        task(
            "go",
            "run",
            &target.folder,
            format!("go run {}", shown_folder(target)),
            "go run .".into(),
        ),
        target.folder.clone(),
    )
}

/// Whether a Go file belongs to a program: `package main`. A file that
/// cannot be read is taken for one, as its name alone cannot say.
fn go_main_package(file: &Path) -> bool {
    let Some(text) = read_head(file, 64 * 1024) else {
        return true;
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix("package ") {
            let name = name
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next();
            return name == Some("main");
        }
    }
    true
}

fn go_file_tasks(target: &Target) -> Vec<RunConfig> {
    if is_go_test_file(&target.file) {
        let mut tasks = Vec::new();
        // The test the caret is in comes first.
        let test = target
            .symbol
            .filter(|symbol| symbol.starts_with("Test") && !symbol.contains("::"));
        if let Some(name) = test {
            tasks.push(go_test(target, Some(name)));
        }
        tasks.push(go_test(target, None));
        return tasks;
    }
    match go_main_package(&target.file) {
        true => vec![go_run(target)],
        // A library has nothing to run but its tests.
        false => vec![go_test(target, None)],
    }
}

fn go_runnable_tasks(runnable: &Runnable, target: &Target) -> Vec<RunConfig> {
    match runnable.kind {
        RunnableKind::GoTest => vec![go_test(target, Some(&runnable.name)), go_test(target, None)],
        RunnableKind::GoMain => vec![go_run(target)],
        _ => Vec::new(),
    }
}

// Rust: cargo finds the nearest manifest above the file's folder.

fn cargo(target: &Target, kind: &str, name: String, command: String) -> RunConfig {
    let id = match kind {
        "run" => target.folder.clone(),
        _ => format!("{}:{command}", target.folder),
    };
    in_folder(
        task("rust", kind, &id, name, command),
        target.folder.clone(),
    )
}

fn rust_file_tasks(target: &Target) -> Vec<RunConfig> {
    vec![
        cargo(target, "run", "cargo run".into(), "cargo run".into()),
        cargo(target, "test", "cargo test".into(), "cargo test".into()),
    ]
}

fn rust_runnable_tasks(runnable: &Runnable, target: &Target) -> Vec<RunConfig> {
    match runnable.kind {
        RunnableKind::RustTest => {
            let path = match runnable
                .class_name
                .as_deref()
                .filter(|name| !name.is_empty())
            {
                Some(modules) => format!("{modules}::{}", runnable.name),
                None => runnable.name.clone(),
            };
            vec![cargo(
                target,
                "test",
                format!("cargo test {}", runnable.name),
                format!("cargo test {}", literal(&path)),
            )]
        }
        RunnableKind::RustMain => {
            vec![cargo(target, "run", "cargo run".into(), "cargo run".into())]
        }
        _ => Vec::new(),
    }
}

// JavaScript, TypeScript and the packages they live in

/// The start of a file, for the few facts a task depends on.
fn read_head(file: &Path, limit: u64) -> Option<String> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(file)
        .ok()?
        .take(limit)
        .read_to_string(&mut text)
        .ok()?;
    Some(text)
}

/// A Node package: the nearest folder at or above a file, inside the
/// checkout, that has a `package.json`.
struct Package {
    folder: PathBuf,
    manifest: serde_json::Value,
}

const MANIFEST_LIMIT: u64 = 1024 * 1024;

impl Package {
    fn of(target: &Target) -> Option<Self> {
        let mut folder = target.file.parent();
        while let Some(at) = folder {
            if !at.starts_with(target.checkout) {
                break;
            }
            let manifest = at.join("package.json");
            if manifest.is_file() {
                let manifest = read_head(&manifest, MANIFEST_LIMIT)
                    .and_then(|text| serde_json::from_str(&text).ok())
                    .unwrap_or(serde_json::Value::Null);
                return Some(Self {
                    folder: at.to_path_buf(),
                    manifest,
                });
            }
            folder = at.parent();
        }
        None
    }

    fn depends_on(&self, name: &str) -> bool {
        ["devDependencies", "dependencies", "peerDependencies"]
            .iter()
            .any(|section| self.manifest[section].get(name).is_some())
    }

    /// The `scripts` in the order the file has them.
    fn scripts(&self) -> Vec<&str> {
        (self.manifest["scripts"].as_object().into_iter().flatten())
            .filter(|(_, command)| command.is_string())
            .map(|(name, _)| name.as_str())
            .collect()
    }

    /// The package manager the checkout is installed with, by the lock file
    /// beside the manifest or above it.
    fn manager(&self, checkout: &Path) -> &'static str {
        for at in self.folder.ancestors() {
            if !at.starts_with(checkout) {
                break;
            }
            let has = |name: &str| at.join(name).is_file();
            if has("pnpm-lock.yaml") {
                return "pnpm";
            }
            if has("yarn.lock") {
                return "yarn";
            }
            if has("bun.lock") || has("bun.lockb") {
                return "bun";
            }
            if has("package-lock.json") {
                break;
            }
        }
        "npm"
    }

    /// Whether a tool is installed for the package: in its own
    /// `node_modules/.bin` or a workspace's above it.
    fn has_tool(&self, name: &str, checkout: &Path) -> bool {
        self.folder
            .ancestors()
            .take_while(|at| at.starts_with(checkout))
            .any(|at| at.join("node_modules").join(".bin").join(name).is_file())
    }

    fn test_runner(&self) -> JsRunner {
        let script = self.manifest["scripts"]["test"].as_str().unwrap_or("");
        let uses = |name: &str| self.depends_on(name) || script.contains(name);
        if uses("vitest") {
            JsRunner::Vitest
        } else if uses("jest") {
            JsRunner::Jest
        } else if uses("mocha") {
            JsRunner::Mocha
        } else {
            JsRunner::Node
        }
    }
}

/// What runs a package's tests: the runner it depends on, else Node's own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JsRunner {
    Vitest,
    Jest,
    Mocha,
    Node,
}

fn typescript(name: &str) -> bool {
    [".ts", ".mts", ".cts", ".tsx"]
        .iter()
        .any(|extension| name.ends_with(extension))
}

/// A test title as a pattern that matches exactly it.
fn pattern_of(title: &str) -> String {
    regex::escape(title)
}

/// The test tasks of a file in a package: the whole file, or what a
/// `filter` names. `suites` are the `describe` titles around `title`.
fn js_test(
    target: &Target,
    package: Option<&Package>,
    filter: Option<(&[&str], &str, RunnableKind)>,
) -> RunConfig {
    let folder = package.map_or(target.checkout, |package| package.folder.as_path());
    let file = (target.file.strip_prefix(folder)).map_or_else(
        |_| target.relative.clone(),
        |relative| relative.to_string_lossy().into_owned(),
    );
    let runner = package.map_or(JsRunner::Node, Package::test_runner);
    // The runners that know a test by its full title join the suites'
    // titles and its own with spaces; Node matches each title by itself.
    let full = |suites: &[&str], title: &str| {
        let mut words: Vec<&str> = suites.to_vec();
        words.push(title);
        words.join(" ")
    };
    let pattern = filter.map(|(suites, title, kind)| match (runner, kind) {
        (JsRunner::Node, _) => format!("^{}$", pattern_of(title)),
        (_, RunnableKind::JsSuite) => format!("^{} ", pattern_of(&full(suites, title))),
        _ => format!("^{}$", pattern_of(&full(suites, title))),
    });
    let (tool, mut command) = match runner {
        JsRunner::Vitest => ("vitest", "npx --no-install vitest run".to_owned()),
        JsRunner::Jest => ("jest", "npx --no-install jest".to_owned()),
        JsRunner::Mocha => ("mocha", "npx --no-install mocha".to_owned()),
        JsRunner::Node => {
            let through_tsx = typescript(&target.name)
                && package.is_some_and(|package| package.has_tool("tsx", target.checkout));
            match through_tsx {
                true => ("node", "npx --no-install tsx --test".to_owned()),
                false => ("node", "node --test".to_owned()),
            }
        }
    };
    if let Some(pattern) = &pattern {
        let option = match runner {
            JsRunner::Vitest | JsRunner::Jest => format!(" -t {}", literal(pattern)),
            JsRunner::Mocha => format!(" --grep {}", literal(pattern)),
            JsRunner::Node => format!(" {}", literal(&format!("--test-name-pattern={pattern}"))),
        };
        command.push_str(&option);
    }
    command.push(' ');
    command.push_str(&literal(&file));
    let shown = match filter {
        Some((_, title, _)) => title.to_owned(),
        None => target.name.clone(),
    };
    let id = match filter {
        Some((suites, title, _)) => format!("{}:{}", target.relative, full(suites, title)),
        None => target.relative.clone(),
    };
    in_folder(
        task(
            "javascript",
            "test",
            &id,
            format!("{tool} test {shown}"),
            command,
        ),
        cwd_of(folder, target.checkout),
    )
}

fn javascript_run(target: &Target, package: Option<&Package>) -> RunConfig {
    // Node runs TypeScript itself only in recent versions; a package that
    // installed tsx means to use it.
    let through_tsx = typescript(&target.name)
        && package.is_some_and(|package| package.has_tool("tsx", target.checkout));
    let runner = match through_tsx {
        true => "npx --no-install tsx",
        false => "node",
    };
    task(
        "javascript",
        "file",
        &target.relative,
        format!("Run {}", target.name),
        format!("{runner} {}", literal(&target.relative)),
    )
}

fn javascript_file_tasks(target: &Target) -> Vec<RunConfig> {
    let package = Package::of(target);
    let mut tasks = Vec::new();
    if is_js_test_file(&target.file) {
        tasks.push(js_test(target, package.as_ref(), None));
    }
    tasks.push(javascript_run(target, package.as_ref()));
    tasks
}

fn javascript_runnable_tasks(runnable: &Runnable, target: &Target) -> Vec<RunConfig> {
    if !matches!(runnable.kind, RunnableKind::JsTest | RunnableKind::JsSuite) {
        return Vec::new();
    }
    let package = Package::of(target);
    let suites: Vec<&str> = (runnable.class_name.as_deref())
        .filter(|suites| !suites.is_empty())
        .map(|suites| suites.split(JS_SUITE_SEPARATOR).collect())
        .unwrap_or_default();
    vec![
        js_test(
            target,
            package.as_ref(),
            Some((&suites, &runnable.name, runnable.kind)),
        ),
        js_test(target, package.as_ref(), None),
    ]
}

/// The scripts a component's file offers: what serves or checks the app.
const COMPONENT_SCRIPTS: &[&str] = &["dev", "serve", "start", "preview", "build", "test"];

/// The scripts of the file's package as tasks, `only` those named when it
/// names any, in that order; else all, as the manifest lists them.
fn package_tasks(target: &Target, only: &[&str]) -> Vec<RunConfig> {
    let Some(package) = Package::of(target) else {
        return Vec::new();
    };
    let manager = package.manager(target.checkout);
    let cwd = cwd_of(&package.folder, target.checkout);
    let scripts = package.scripts();
    let offered: Vec<&str> = match only.is_empty() {
        true => scripts,
        false => (only.iter().copied())
            .filter(|name| scripts.contains(name))
            .collect(),
    };
    (offered.into_iter())
        .map(|script| {
            in_folder(
                task(
                    "node",
                    "script",
                    &format!("{cwd}:{script}"),
                    format!("{manager} run {script}"),
                    format!("{manager} run {}", literal(script)),
                ),
                cwd.clone(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::resolve::resolve;
    use super::*;
    use crate::code::toolchain::Toolchain;

    /// A checkout with a package, a loose test file and awkward names.
    fn checkout() -> (tempfile::TempDir, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("tree");
        for file in [
            "manage.py",
            "test_top.py",
            "src/orders/__init__.py",
            "src/orders/api.py",
            "src/orders/tests/__init__.py",
            "src/orders/tests/test_api.py",
            "tests/test_loose.py",
            "my scripts/$cost report.py",
            "bad-name/__init__.py",
            "bad-name/test_x.py",
            ".venv/bin/python",
        ] {
            let path = checkout.join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, "").unwrap();
        }
        (root, checkout)
    }

    fn context(checkout: &Path, file: &str) -> RunContext {
        RunContext::new(checkout, checkout).with_file(checkout.join(file))
    }

    type Shape = (&'static str, &'static str, &'static str);

    /// Name, command and cwd of each task.
    fn shape(tasks: &[RunConfig]) -> Vec<(&str, &str, &str)> {
        tasks
            .iter()
            .map(|task| (task.name.as_str(), task.command.as_str(), task.cwd.as_str()))
            .collect()
    }

    fn runnable(kind: RunnableKind, name: &str, class_name: Option<&str>) -> Runnable {
        Runnable {
            kind,
            name: name.into(),
            class_name: class_name.map(str::to_owned),
            row: 4,
        }
    }

    #[test]
    fn python_files_offer_run_and_run_as_module() {
        let (_root, checkout) = checkout();
        let cases: [(&str, &[Shape]); 3] = [
            ("manage.py", &[("Run manage.py", "$PYTHON manage.py", "")]),
            (
                "src/orders/api.py",
                &[
                    ("Run api.py", "$PYTHON src/orders/api.py", ""),
                    ("Run module orders.api", "$PYTHON -m orders.api", "src"),
                ],
            ),
            (
                "my scripts/$cost report.py",
                &[(
                    "Run $cost report.py",
                    "$PYTHON 'my scripts/$$cost report.py'",
                    "",
                )],
            ),
        ];
        for (file, expected) in cases {
            let tasks = builtin_tasks(&context(&checkout, file), TestRunner::Pytest);
            assert_eq!(shape(&tasks), expected, "{file}");
            assert!(tasks.iter().all(RunConfig::is_builtin));
        }
    }

    #[test]
    fn python_test_files_offer_the_runners_tasks_first() {
        let (_root, checkout) = checkout();
        let file = "src/orders/tests/test_api.py";
        let mut focused = context(&checkout, file);
        assert_eq!(
            shape(&builtin_tasks(&focused, TestRunner::Pytest)),
            [
                (
                    "pytest test_api.py",
                    "$PYTHON -m pytest src/orders/tests/test_api.py",
                    ""
                ),
                (
                    "Run test_api.py",
                    "$PYTHON src/orders/tests/test_api.py",
                    ""
                ),
                (
                    "Run module orders.tests.test_api",
                    "$PYTHON -m orders.tests.test_api",
                    "src"
                ),
            ]
        );
        assert_eq!(
            shape(&builtin_tasks(&focused, TestRunner::Unittest))[0],
            (
                "unittest test_api.py",
                "$PYTHON -m unittest orders.tests.test_api",
                "src"
            )
        );

        // The caret in a test puts that test first.
        focused.symbol = Some("TestOrders::test_post".into());
        assert_eq!(
            shape(&builtin_tasks(&focused, TestRunner::Pytest))[..2],
            [
                (
                    "pytest TestOrders::test_post",
                    "$PYTHON -m pytest src/orders/tests/test_api.py::TestOrders::test_post",
                    ""
                ),
                (
                    "pytest test_api.py",
                    "$PYTHON -m pytest src/orders/tests/test_api.py",
                    ""
                ),
            ]
        );
        assert_eq!(
            shape(&builtin_tasks(&focused, TestRunner::Unittest))[0],
            (
                "unittest TestOrders.test_post",
                "$PYTHON -m unittest orders.tests.test_api.TestOrders.test_post",
                "src"
            )
        );
        focused.symbol = Some("TestOrders".into());
        assert_eq!(
            builtin_tasks(&focused, TestRunner::Pytest)[0].name,
            "pytest TestOrders"
        );
        // A helper is not a test: the file's tasks only.
        focused.symbol = Some("TestOrders::make_order".into());
        assert_eq!(
            builtin_tasks(&focused, TestRunner::Pytest)[0].name,
            "pytest test_api.py"
        );
        // A test-like symbol in a file pytest would not collect is ignored.
        let mut plain = context(&checkout, "src/orders/api.py");
        plain.symbol = Some("test_connection".into());
        assert_eq!(
            builtin_tasks(&plain, TestRunner::Pytest)[0].name,
            "Run api.py"
        );
    }

    #[test]
    fn nothing_is_offered_without_a_file_or_for_an_unknown_language() {
        let (_root, checkout) = checkout();
        let unfocused = RunContext::new(&checkout, &checkout);
        assert!(builtin_tasks(&unfocused, TestRunner::Pytest).is_empty());
        assert!(builtin_tasks(&context(&checkout, "notes.txt"), TestRunner::Pytest).is_empty());
        assert!(builtin_tasks(&context(&checkout, "Makefile"), TestRunner::Pytest).is_empty());
        let marker = runnable(RunnableKind::PythonMain, "x", None);
        assert!(runnable_tasks(&marker, &unfocused, TestRunner::Pytest).is_empty());
        assert_eq!(task_languages()[0], "python");
    }

    #[test]
    fn test_files_follow_pytests_naming() {
        let cases = [
            ("test_api.py", true),
            ("api_test.py", true),
            ("pkg/tests/test_a.py", true),
            ("testing.py", false),
            ("conftest.py", false),
            ("api.py", false),
            ("test_api.txt", false),
            ("test_.pyc", false),
        ];
        for (path, expected) in cases {
            assert_eq!(is_python_test_file(Path::new(path)), expected, "{path}");
        }
    }

    #[test]
    fn python_markers_map_to_commands() {
        use RunnableKind::*;
        use TestRunner::*;
        let (_root, checkout) = checkout();
        let packaged = "src/orders/tests/test_api.py";
        let loose = "tests/test_loose.py";
        let cases: [(&str, Runnable, TestRunner, &[Shape]); 12] = [
            (
                packaged,
                runnable(PythonTestFunction, "test_post", Some("TestOrders")),
                Pytest,
                &[(
                    "pytest TestOrders::test_post",
                    "$PYTHON -m pytest src/orders/tests/test_api.py::TestOrders::test_post",
                    "",
                )],
            ),
            (
                packaged,
                runnable(PythonTestFunction, "test_plain", None),
                Pytest,
                &[(
                    "pytest test_plain",
                    "$PYTHON -m pytest src/orders/tests/test_api.py::test_plain",
                    "",
                )],
            ),
            (
                packaged,
                runnable(PythonTestClass, "TestOrders", None),
                Pytest,
                &[(
                    "pytest TestOrders",
                    "$PYTHON -m pytest src/orders/tests/test_api.py::TestOrders",
                    "",
                )],
            ),
            (
                packaged,
                runnable(PythonTestClass, "TestInner", Some("TestOuter")),
                Pytest,
                &[(
                    "pytest TestOuter::TestInner",
                    "$PYTHON -m pytest src/orders/tests/test_api.py::TestOuter::TestInner",
                    "",
                )],
            ),
            (
                packaged,
                runnable(PythonTestFunction, "test_post", Some("TestOrders")),
                Unittest,
                &[(
                    "unittest TestOrders.test_post",
                    "$PYTHON -m unittest orders.tests.test_api.TestOrders.test_post",
                    "src",
                )],
            ),
            (
                packaged,
                runnable(
                    PythonTestFunction,
                    "test_deep",
                    Some("TestOuter::TestInner"),
                ),
                Unittest,
                &[(
                    "unittest TestOuter.TestInner.test_deep",
                    "$PYTHON -m unittest orders.tests.test_api.TestOuter.TestInner.test_deep",
                    "src",
                )],
            ),
            (
                packaged,
                runnable(PythonTestClass, "TestOrders", None),
                Unittest,
                &[(
                    "unittest TestOrders",
                    "$PYTHON -m unittest orders.tests.test_api.TestOrders",
                    "src",
                )],
            ),
            // unittest cannot address a function outside a class.
            (
                packaged,
                runnable(PythonTestFunction, "test_plain", None),
                Unittest,
                &[],
            ),
            // Outside a package the module is the file, found from its folder.
            (
                loose,
                runnable(PythonTestClass, "TestLoose", None),
                Unittest,
                &[(
                    "unittest TestLoose",
                    "$PYTHON -m unittest test_loose.TestLoose",
                    "tests",
                )],
            ),
            // A package whose name is no identifier cannot be imported.
            (
                "bad-name/test_x.py",
                runnable(PythonTestClass, "TestX", None),
                Unittest,
                &[],
            ),
            (
                packaged,
                runnable(PythonMain, "test_api.py", None),
                Pytest,
                &[
                    (
                        "Run test_api.py",
                        "$PYTHON src/orders/tests/test_api.py",
                        "",
                    ),
                    (
                        "Run module orders.tests.test_api",
                        "$PYTHON -m orders.tests.test_api",
                        "src",
                    ),
                ],
            ),
            // A marker of another language's kind in a Python file.
            (packaged, runnable(GoTest, "TestX", None), Pytest, &[]),
        ];
        for (file, marker, runner, expected) in cases {
            let tasks = runnable_tasks(&marker, &context(&checkout, file), runner);
            assert_eq!(shape(&tasks), expected, "{file} {marker:?} {runner:?}");
        }
        // The whole unittest file by path when it has no module name.
        let whole = builtin_tasks(&context(&checkout, "bad-name/test_x.py"), Unittest);
        assert_eq!(
            shape(&whole)[0],
            (
                "unittest test_x.py",
                "$PYTHON -m unittest bad-name/test_x.py",
                ""
            )
        );
    }

    #[test]
    fn tasks_resolve_to_exact_arguments_in_any_checkout() {
        let (_root, checkout) = checkout();
        let toolchain = Toolchain {
            venv: Some(checkout.join(".venv")),
            ..Toolchain::default()
        };
        let python = checkout
            .join(".venv/bin/python")
            .to_string_lossy()
            .into_owned();

        let focused = context(&checkout, "my scripts/$cost report.py");
        let run = &builtin_tasks(&focused, TestRunner::Pytest)[0];
        let spawn = resolve(run, &focused, &toolchain).unwrap();
        assert_eq!(spawn.label, "Run $cost report.py");
        assert_eq!(spawn.command, python);
        assert_eq!(spawn.args, ["my scripts/$cost report.py"]);
        assert_eq!(spawn.cwd, checkout);

        // A remembered task needs no focused file, and follows the checkout.
        let focused = context(&checkout, "src/orders/tests/test_api.py");
        let marker = runnable(
            RunnableKind::PythonTestFunction,
            "test_post",
            Some("TestOrders"),
        );
        let single = &runnable_tasks(&marker, &focused, TestRunner::Unittest)[0];
        let elsewhere = RunContext::new("/other/worktree", &checkout);
        let spawn = resolve(single, &elsewhere, &toolchain).unwrap();
        assert_eq!(
            spawn.args,
            [
                "-m",
                "unittest",
                "orders.tests.test_api.TestOrders.test_post"
            ]
        );
        assert_eq!(spawn.cwd, PathBuf::from("/other/worktree/src"));

        // A file outside the checkout is named in full.
        let outside =
            RunContext::new(checkout.join("src"), &checkout).with_file(checkout.join("manage.py"));
        let run = &builtin_tasks(&outside, TestRunner::Pytest)[0];
        let spawn = resolve(run, &outside, &toolchain).unwrap();
        assert_eq!(spawn.args, [checkout.join("manage.py").to_string_lossy()]);
    }

    #[test]
    fn ids_name_the_target() {
        let (_root, checkout) = checkout();
        let focused = context(&checkout, "src/orders/tests/test_api.py");
        let ids: Vec<String> = builtin_tasks(&focused, TestRunner::Pytest)
            .into_iter()
            .map(|task| task.id)
            .collect();
        assert_eq!(
            ids,
            [
                "builtin:python:pytest:src/orders/tests/test_api.py",
                "builtin:python:file:src/orders/tests/test_api.py",
                "builtin:python:module:orders.tests.test_api",
            ]
        );
    }

    #[test]
    fn other_languages_have_their_obvious_tasks() {
        use RunnableKind::*;
        let checkout = Path::new("/work/tree");
        let file_cases: [(&str, &[Shape]); 7] = [
            (
                "cmd/api/main.go",
                &[("go run cmd/api", "go run .", "cmd/api")],
            ),
            ("main.go", &[("go run .", "go run .", "")]),
            (
                "pkg/orders/orders_test.go",
                &[("go test pkg/orders", "go test .", "pkg/orders")],
            ),
            (
                "crates/core/src/lib.rs",
                &[
                    ("cargo run", "cargo run", "crates/core/src"),
                    ("cargo test", "cargo test", "crates/core/src"),
                ],
            ),
            (
                "scripts/build.mjs",
                &[("Run build.mjs", "node scripts/build.mjs", "")],
            ),
            (
                "scripts/seed data.ts",
                &[("Run seed data.ts", "node 'scripts/seed data.ts'", "")],
            ),
            ("web/App.tsx", &[("Run App.tsx", "node web/App.tsx", "")]),
        ];
        for (file, expected) in file_cases {
            let tasks = builtin_tasks(&context(checkout, file), TestRunner::Pytest);
            assert_eq!(shape(&tasks), expected, "{file}");
        }
        let marker_cases: [(&str, Runnable, &[Shape]); 6] = [
            (
                "pkg/orders/orders_test.go",
                runnable(GoTest, "TestPost", None),
                &[
                    (
                        "go test TestPost",
                        "go test -run '^TestPost$$' .",
                        "pkg/orders",
                    ),
                    ("go test pkg/orders", "go test .", "pkg/orders"),
                ],
            ),
            (
                "cmd/api/main.go",
                runnable(GoMain, "main", None),
                &[("go run cmd/api", "go run .", "cmd/api")],
            ),
            (
                "src/lib.rs",
                runnable(RustTest, "parses", Some("tests")),
                &[("cargo test parses", "cargo test tests::parses", "src")],
            ),
            (
                "src/main.rs",
                runnable(RustMain, "main", None),
                &[("cargo run", "cargo run", "src")],
            ),
            ("src/main.rs", runnable(PythonMain, "main", None), &[]),
            ("web/app.ts", runnable(RustMain, "main", None), &[]),
        ];
        for (file, marker, expected) in marker_cases {
            let tasks = runnable_tasks(&marker, &context(checkout, file), TestRunner::Pytest);
            assert_eq!(shape(&tasks), expected, "{file} {marker:?}");
        }
        // The anchors survive splitting and substitution.
        let go = context(checkout, "pkg/orders/orders_test.go");
        let single =
            &runnable_tasks(&runnable(GoTest, "TestPost", None), &go, TestRunner::Pytest)[0];
        let spawn = resolve(single, &go, &Toolchain::default()).unwrap();
        assert_eq!(spawn.command, "go");
        assert_eq!(spawn.args, ["test", "-run", "^TestPost$", "."]);
        assert_eq!(spawn.cwd, PathBuf::from("/work/tree/pkg/orders"));
    }

    fn write(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn a_go_file_runs_as_a_program_or_as_its_packages_tests() {
        let folder = tempfile::tempdir().unwrap();
        let checkout = folder.path();
        write(
            checkout,
            "cmd/api/main.go",
            "// Command api.\npackage main\n\nfunc main() {}\n",
        );
        write(checkout, "pkg/orders/orders.go", "package orders\n");
        write(checkout, "pkg/orders/orders_test.go", "package orders\n");
        let tasks = |file: &str, symbol: Option<&str>| {
            let mut context = context(checkout, file);
            context.symbol = symbol.map(str::to_owned);
            builtin_tasks(&context, TestRunner::Pytest)
        };
        assert_eq!(
            shape(&tasks("cmd/api/main.go", None)),
            [("go run cmd/api", "go run .", "cmd/api")]
        );
        // A library file has no program: its package's tests instead.
        assert_eq!(
            shape(&tasks("pkg/orders/orders.go", None)),
            [("go test pkg/orders", "go test .", "pkg/orders")]
        );
        // In a test file the caret's test comes first.
        assert_eq!(
            shape(&tasks("pkg/orders/orders_test.go", Some("TestPost"))),
            [
                (
                    "go test TestPost",
                    "go test -run '^TestPost$$' .",
                    "pkg/orders"
                ),
                ("go test pkg/orders", "go test .", "pkg/orders"),
            ]
        );
        assert_eq!(
            shape(&tasks("pkg/orders/orders_test.go", Some("helper"))),
            [("go test pkg/orders", "go test .", "pkg/orders")]
        );
        assert!(is_go_test_file(Path::new("a/b_test.go")));
        assert!(!is_go_test_file(Path::new("a/test.go")));
    }

    #[test]
    fn javascript_tests_run_with_the_packages_runner() {
        use RunnableKind::*;
        let folder = tempfile::tempdir().unwrap();
        let checkout = folder.path();
        write(
            checkout,
            "web/package.json",
            r#"{ "scripts": { "test": "vitest" }, "devDependencies": { "vitest": "^3" } }"#,
        );
        write(checkout, "web/src/math.test.ts", "");
        write(checkout, "web/src/math.ts", "");
        write(checkout, "web/node_modules/.bin/tsx", "");
        write(
            checkout,
            "api/package.json",
            r#"{ "devDependencies": { "jest": "^29" } }"#,
        );
        write(checkout, "api/__tests__/orders.js", "");
        write(checkout, "tools/package.json", r#"{ "name": "tools" }"#);
        write(checkout, "tools/sum.spec.mjs", "");
        write(checkout, "loose/check.test.js", "");

        for (path, test) in [
            ("a/math.test.ts", true),
            ("a/math.spec.jsx", true),
            ("a/__tests__/math.js", true),
            ("a/math.ts", false),
            ("a/test.ts", false),
            ("a/__tests__/notes.md", false),
            ("a/math.test.py", false),
        ] {
            assert_eq!(is_js_test_file(Path::new(path)), test, "{path}");
        }

        let file = |name: &str| builtin_tasks(&context(checkout, name), TestRunner::Pytest);
        assert_eq!(
            shape(&file("web/src/math.test.ts")),
            [
                (
                    "vitest test math.test.ts",
                    "npx --no-install vitest run src/math.test.ts",
                    "web"
                ),
                (
                    "Run math.test.ts",
                    "npx --no-install tsx web/src/math.test.ts",
                    ""
                ),
            ]
        );
        // tsx only where the package installed it.
        assert_eq!(
            shape(&file("web/src/math.ts")),
            [("Run math.ts", "npx --no-install tsx web/src/math.ts", "")]
        );
        assert_eq!(
            shape(&file("api/__tests__/orders.js")),
            [
                (
                    "jest test orders.js",
                    "npx --no-install jest __tests__/orders.js",
                    "api"
                ),
                ("Run orders.js", "node api/__tests__/orders.js", ""),
            ]
        );
        // No runner among the dependencies: Node's own.
        assert_eq!(
            shape(&file("tools/sum.spec.mjs"))[0],
            (
                "node test sum.spec.mjs",
                "node --test sum.spec.mjs",
                "tools"
            )
        );
        // No package at all: from the checkout.
        assert_eq!(
            shape(&file("loose/check.test.js"))[0],
            (
                "node test check.test.js",
                "node --test loose/check.test.js",
                ""
            )
        );

        let marker = |name: &str, runnable: &Runnable| {
            runnable_tasks(runnable, &context(checkout, name), TestRunner::Pytest)
        };
        let suites = format!("math{JS_SUITE_SEPARATOR}add");
        let nested = runnable(JsTest, "adds (2 + 3)", Some(&suites));
        let tasks = marker("web/src/math.test.ts", &nested);
        assert_eq!(tasks.len(), 2);
        assert_eq!(tasks[0].name, "vitest test adds (2 + 3)");
        let run = context(checkout, "web/src/math.test.ts");
        let spawn = resolve(&tasks[0], &run, &Toolchain::default()).unwrap();
        assert_eq!(spawn.command, "npx");
        assert_eq!(
            spawn.args,
            [
                "--no-install",
                "vitest",
                "run",
                "-t",
                r"^math add adds \(2 \+ 3\)$",
                "src/math.test.ts"
            ]
        );
        assert_eq!(spawn.cwd, checkout.join("web"));
        assert_eq!(
            tasks[1].command,
            "npx --no-install vitest run src/math.test.ts"
        );
        // A suite takes everything under its title.
        let suite = runnable(JsSuite, "add", Some("math"));
        let spawn = resolve(
            &marker("api/__tests__/orders.js", &suite)[0],
            &run,
            &Toolchain::default(),
        )
        .unwrap();
        assert_eq!(
            spawn.args,
            [
                "--no-install",
                "jest",
                "-t",
                "^math add ",
                "__tests__/orders.js"
            ]
        );
        // Node matches a title by itself.
        let spawn = resolve(
            &marker("tools/sum.spec.mjs", &nested)[0],
            &run,
            &Toolchain::default(),
        )
        .unwrap();
        assert_eq!(spawn.command, "node");
        assert_eq!(
            spawn.args,
            [
                "--test",
                r"--test-name-pattern=^adds \(2 \+ 3\)$",
                "sum.spec.mjs"
            ]
        );
        // Markers of another language have nothing here.
        assert!(marker("web/src/math.test.ts", &runnable(GoTest, "TestX", None)).is_empty());
    }

    #[test]
    fn a_packages_scripts_are_its_tasks() {
        let folder = tempfile::tempdir().unwrap();
        let checkout = folder.path();
        write(
            checkout,
            "web/package.json",
            r#"{ "scripts": { "lint": "eslint .", "dev": "vite", "build": "vite build", "odd name": "x", "broken": 3 } }"#,
        );
        write(checkout, "pnpm-lock.yaml", "");
        write(checkout, "web/src/App.vue", "");
        write(checkout, "docs/Page.vue", "");
        write(
            checkout,
            "api/package.json",
            r#"{ "scripts": { "start": "node ." } }"#,
        );
        write(checkout, "api/package-lock.json", "{}");
        let file = |name: &str| builtin_tasks(&context(checkout, name), TestRunner::Pytest);
        // The manifest lists every script, in its own order.
        assert_eq!(
            shape(&file("web/package.json")),
            [
                ("pnpm run lint", "pnpm run lint", "web"),
                ("pnpm run dev", "pnpm run dev", "web"),
                ("pnpm run build", "pnpm run build", "web"),
                ("pnpm run odd name", "pnpm run 'odd name'", "web"),
            ]
        );
        // A component offers what serves and builds the app, serving first.
        assert_eq!(
            shape(&file("web/src/App.vue")),
            [
                ("pnpm run dev", "pnpm run dev", "web"),
                ("pnpm run build", "pnpm run build", "web"),
            ]
        );
        assert_eq!(file("web/src/App.vue")[0].id, "builtin:node:script:web:dev");
        // Its own lock file decides for a package that has one.
        assert_eq!(
            shape(&file("api/package.json")),
            [("npm run start", "npm run start", "api")]
        );
        assert!(file("docs/Page.vue").is_empty());
        assert!(task_languages().contains(&"vue"));
    }
}
