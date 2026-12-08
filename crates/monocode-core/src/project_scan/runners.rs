//! Task runners: Make, just, Task and Procfile, one suggestion per target.
use super::walk::{title, Dir};
use super::{suggest, Draft, Role, Tier};
use std::collections::HashSet;

/// At most this many targets of one file are suggested.
const MAX_TARGETS: usize = 10;

/// Targets most projects mean the same thing by, in the order shown; the
/// scan is sure of these and suggests the others unticked.
const COMMON: [&str; 16] = [
    "dev", "run", "start", "serve", "up", "test", "tests", "lint", "check", "fmt", "format",
    "build", "migrate", "install", "setup", "deploy",
];

fn icon(target: &str) -> &'static str {
    match target {
        "dev" | "run" | "start" | "serve" | "up" | "watch" => "play",
        "test" | "tests" | "unit" | "e2e" | "coverage" => "test-tube",
        "lint" | "check" | "fmt" | "format" | "typecheck" | "clippy" => "wand",
        "build" | "release" | "dist" | "compile" | "bundle" => "hammer",
        "migrate" | "deploy" | "publish" => "rocket",
        "install" | "setup" | "deps" | "bootstrap" => "package",
        "debug" => "bug",
        "db" | "seed" => "database",
        _ => "terminal",
    }
}

/// "Test all" for the root's Makefile, "Test backend" for one in
/// `backend/`; `tool target` for the rest.
fn name(tool: &str, target: &str, dir: &Dir) -> String {
    let place = if dir.rel.is_empty() {
        "all".to_owned()
    } else {
        dir.leaf().to_owned()
    };
    let verb = match target {
        "test" | "tests" => "Test",
        "lint" => "Lint",
        "check" => "Check",
        "fmt" | "format" => "Format",
        "build" => "Build",
        "install" | "setup" => "Install",
        _ => return format!("{tool} {target}"),
    };
    format!("{verb} {place}")
}

/// Common targets first, then the others in file order.
fn ordered(targets: Vec<String>) -> Vec<(String, bool)> {
    let mut seen = HashSet::new();
    let targets: Vec<String> = targets
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .collect();
    let mut out: Vec<(String, bool)> = COMMON
        .iter()
        .filter(|c| targets.iter().any(|t| t == *c))
        .map(|c| (c.to_string(), true))
        .collect();
    out.extend(
        targets
            .into_iter()
            .filter(|t| !COMMON.contains(&t.as_str()))
            .map(|t| (t, false)),
    );
    out.truncate(MAX_TARGETS);
    out
}

fn make_targets(text: &str) -> Vec<String> {
    let mut targets = Vec::new();
    for line in text.lines() {
        if line.starts_with(['\t', ' ', '#', '.']) {
            continue;
        }
        let Some((head, rest)) = line.split_once(':') else {
            continue;
        };
        if rest.starts_with('=') || head.contains(['$', '%', '=', '(']) {
            continue;
        }
        for target in head.split_whitespace() {
            if target
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '/' | '.'))
            {
                targets.push(target.to_owned());
            }
        }
    }
    targets
}

fn just_recipes(text: &str) -> Vec<String> {
    let mut recipes = Vec::new();
    for line in text.lines() {
        if line.starts_with([' ', '\t', '#', '[']) || line.trim().is_empty() {
            continue;
        }
        let first = line.split_whitespace().next().unwrap_or("");
        if matches!(first, "set" | "alias" | "export" | "import" | "mod") || line.contains(":=") {
            continue;
        }
        let Some((head, _)) = line.split_once(':') else {
            continue;
        };
        let recipe = head
            .split_whitespace()
            .next()
            .unwrap_or("")
            .trim_start_matches('@');
        if !recipe.is_empty()
            && !recipe.starts_with('_')
            && recipe
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        {
            recipes.push(recipe.to_owned());
        }
    }
    recipes
}

fn taskfile_tasks(text: &str) -> Vec<String> {
    let Ok(docs) = yaml_rust2::YamlLoader::load_from_str(text) else {
        return Vec::new();
    };
    let Some(tasks) = docs.first().and_then(|d| d["tasks"].as_hash()) else {
        return Vec::new();
    };
    tasks
        .iter()
        .filter(|(_, task)| !task["internal"].as_bool().unwrap_or(false))
        .filter_map(|(name, _)| name.as_str().map(str::to_owned))
        .filter(|name| !name.starts_with('_') && !name.contains(':'))
        .collect()
}

/// A task runner, by its file.
struct Tool {
    files: &'static [&'static str],
    /// The program, also the technology's id.
    program: &'static str,
    name: &'static str,
    icon: &'static str,
    /// What it calls what it runs.
    what: &'static str,
    parse: fn(&str) -> Vec<String>,
}

const TOOLS: [Tool; 3] = [
    Tool {
        files: &["Makefile", "makefile", "GNUmakefile"],
        program: "make",
        name: "Make",
        icon: "makefile",
        what: "target",
        parse: make_targets,
    },
    Tool {
        files: &["justfile", "Justfile", ".justfile"],
        program: "just",
        name: "just",
        icon: "just",
        what: "recipe",
        parse: just_recipes,
    },
    Tool {
        files: &["Taskfile.yml", "Taskfile.yaml", "taskfile.yml"],
        program: "task",
        name: "Task",
        icon: "taskfile",
        what: "task",
        parse: taskfile_tasks,
    },
];

/// A technology for each task runner file in `dir`.
pub(super) fn find(dir: &Dir) -> Vec<Draft> {
    let mut drafts = Vec::new();
    let folder = dir.rel.as_str();
    for tool in TOOLS {
        let Some((file, text)) = tool.files.iter().find_map(|f| dir.read(f).map(|t| (*f, t)))
        else {
            continue;
        };
        let program = tool.program;
        let mut draft = Draft::new(
            Tier::Runner,
            program,
            tool.name,
            tool.name,
            tool.icon,
            folder,
        );
        draft.tech.source = dir.shown(file);
        for (target, sure) in ordered((tool.parse)(&text)) {
            let mut s = suggest(
                icon(&target),
                format!("{program} {target}"),
                folder,
                format!("{} {target}", tool.what),
            );
            s.name = name(program, &target, dir);
            s.sure = sure;
            draft.add(Role::Named, s);
        }
        drafts.push(draft);
    }
    if let Some(text) = dir.read("Procfile") {
        let mut draft = Draft::new(
            Tier::Runner,
            "procfile",
            "Procfile",
            "Procfile",
            "heroku",
            folder,
        );
        draft.tech.source = dir.shown("Procfile");
        for line in text.lines().take(MAX_TARGETS) {
            let Some((process, command)) = line.split_once(':') else {
                continue;
            };
            let process = process.trim();
            if process.is_empty() || process.starts_with('#') || process.contains(' ') {
                continue;
            }
            let process_icon = match process {
                "web" => "play",
                "worker" => "package",
                "release" => "rocket",
                _ => "terminal",
            };
            let mut s = suggest(
                process_icon,
                command.trim(),
                folder,
                format!("process {process}"),
            );
            s.name = format!("{} (Procfile)", title(process));
            s.sure = false;
            draft.add(Role::Named, s);
        }
        drafts.push(draft);
    }
    drafts
}
