//! JavaScript and TypeScript: `package.json` scripts, run with the package
//! manager the lockfile names, named after the framework the dependencies
//! name.
use super::walk::{Dir, Project};
use super::{suggest, Draft, Role, Tier};
use crate::code::run::Wait;
use serde_json::Value;

/// A framework recognized by a dependency.
struct Framework {
    dependency: &'static [&'static str],
    id: &'static str,
    name: &'static str,
    icon: &'static str,
    port: Option<u16>,
    tier: Tier,
}

const fn fw(
    dependency: &'static [&'static str],
    id: &'static str,
    name: &'static str,
    icon: &'static str,
    port: Option<u16>,
    tier: Tier,
) -> Framework {
    Framework {
        dependency,
        id,
        name,
        icon,
        port,
        tier,
    }
}

/// Most specific first: Next.js depends on React, Nuxt on Vue.
const FRAMEWORKS: [Framework; 17] = [
    fw(
        &["next"],
        "next",
        "Next.js",
        "next",
        Some(3000),
        Tier::Frontend,
    ),
    fw(
        &["nuxt", "nuxt3"],
        "nuxt",
        "Nuxt",
        "nuxt",
        Some(3000),
        Tier::Frontend,
    ),
    fw(
        &["@sveltejs/kit"],
        "sveltekit",
        "SvelteKit",
        "svelte",
        Some(5173),
        Tier::Frontend,
    ),
    fw(
        &["astro"],
        "astro",
        "Astro",
        "astro",
        Some(4321),
        Tier::Frontend,
    ),
    fw(
        &["@remix-run/dev", "@remix-run/react"],
        "remix",
        "Remix",
        "remix",
        Some(5173),
        Tier::Frontend,
    ),
    fw(
        &["gatsby"],
        "gatsby",
        "Gatsby",
        "gatsby",
        Some(8000),
        Tier::Frontend,
    ),
    fw(
        &["@angular/core"],
        "angular",
        "Angular",
        "typescript",
        Some(4200),
        Tier::Frontend,
    ),
    fw(
        &["ember-source"],
        "ember",
        "Ember",
        "ember",
        Some(4200),
        Tier::Frontend,
    ),
    fw(
        &["svelte"],
        "svelte",
        "Svelte",
        "svelte",
        Some(5173),
        Tier::Frontend,
    ),
    fw(&["vue"], "vue", "Vue", "vue", Some(5173), Tier::Frontend),
    fw(
        &["react", "react-dom"],
        "react",
        "React",
        "react",
        Some(5173),
        Tier::Frontend,
    ),
    fw(
        &["solid-js"],
        "solid",
        "Solid",
        "javascript",
        Some(5173),
        Tier::Frontend,
    ),
    fw(
        &["vite"],
        "vite",
        "Vite",
        "vite",
        Some(5173),
        Tier::Frontend,
    ),
    fw(
        &["@nestjs/core"],
        "nest",
        "NestJS",
        "nest",
        Some(3000),
        Tier::Backend,
    ),
    fw(
        &["express"],
        "express",
        "Express",
        "nodejs",
        None,
        Tier::Backend,
    ),
    fw(
        &["fastify"],
        "fastify",
        "Fastify",
        "nodejs",
        None,
        Tier::Backend,
    ),
    fw(
        &["koa", "hono"],
        "node",
        "Node.js",
        "nodejs",
        None,
        Tier::Backend,
    ),
];

/// The port a dev server's program listens on unless told otherwise.
fn program_port(program: &str, script: &str) -> Option<u16> {
    Some(match program {
        "vite" | "svelte-kit" | "remix" if !script.contains("remix-serve") => 5173,
        "next" | "nuxt" | "nuxi" | "react-scripts" | "craco" | "nest" | "remix-serve" => 3000,
        "ng" => 4200,
        "astro" => 4321,
        "gatsby" => 8000,
        "vue-cli-service" | "webpack" | "webpack-dev-server" => 8080,
        "expo" => 8081,
        _ => return None,
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Manager {
    Bun,
    Pnpm,
    Yarn,
    Npm,
}

impl Manager {
    fn run(self, script: &str) -> String {
        match self {
            Manager::Bun => format!("bun run {script}"),
            Manager::Pnpm => format!("pnpm {script}"),
            Manager::Yarn => format!("yarn {script}"),
            Manager::Npm => format!("npm run {script}"),
        }
    }
}

const LOCKFILES: [(&str, Manager); 5] = [
    ("bun.lockb", Manager::Bun),
    ("bun.lock", Manager::Bun),
    ("pnpm-lock.yaml", Manager::Pnpm),
    ("yarn.lock", Manager::Yarn),
    ("package-lock.json", Manager::Npm),
];

/// The package manager, and the lockfile it was told by as shown: the
/// folder's own, or a workspace root's above it.
fn manager(project: &Project, dir: &Dir, package: &Value) -> (Manager, Option<String>) {
    for at in project.up(&dir.rel) {
        for (file, manager) in LOCKFILES {
            if at.has(file) {
                let shown = if at.rel == dir.rel {
                    file.to_owned()
                } else {
                    at.shown(file)
                };
                return (manager, Some(shown));
            }
        }
    }
    let declared = package["packageManager"].as_str().unwrap_or("");
    let manager = if declared.starts_with("bun") {
        Manager::Bun
    } else if declared.starts_with("pnpm") {
        Manager::Pnpm
    } else if declared.starts_with("yarn") {
        Manager::Yarn
    } else {
        Manager::Npm
    };
    (manager, None)
}

/// The program a script runs, past `cross-env`, `KEY=value` and `npx`.
fn program(script: &str) -> &str {
    script
        .split_whitespace()
        .find(|word| {
            !word.contains('=')
                && !matches!(
                    *word,
                    "cross-env" | "npx" | "pnpx" | "bunx" | "dotenv" | "--" | "env" | "exec"
                )
        })
        .unwrap_or("")
}

/// A port the script sets: `--port 3001`, `--port=3001`, `-p 3001`,
/// `PORT=3001`.
fn script_port(script: &str) -> Option<u16> {
    let words: Vec<&str> = script.split_whitespace().collect();
    for (i, word) in words.iter().enumerate() {
        for prefix in ["--port=", "PORT=", "-p="] {
            if let Some(value) = word.strip_prefix(prefix) {
                if let Ok(port) = value.parse() {
                    return Some(port);
                }
            }
        }
        if matches!(*word, "--port" | "-p") {
            if let Some(port) = words.get(i + 1).and_then(|w| w.parse().ok()) {
                return Some(port);
            }
        }
    }
    None
}

/// `scripts.dev`, or `scripts["test:unit"]` for a name that needs quotes.
fn shown_script(name: &str) -> String {
    if name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        format!("scripts.{name}")
    } else {
        format!("scripts[\"{name}\"]")
    }
}

fn why(name: &str, script: &str) -> String {
    let program = program(script);
    if program.is_empty() {
        shown_script(name)
    } else {
        format!("{} runs {program}", shown_script(name))
    }
}

pub(super) fn find(project: &Project, dir: &Dir) -> Option<Draft> {
    let package: Value = serde_json::from_str(&dir.read("package.json")?).ok()?;
    let scripts = package["scripts"].as_object()?;
    let script = |name: &str| scripts.get(name).and_then(Value::as_str);
    let has_dep = |name: &str| {
        ["dependencies", "devDependencies"]
            .iter()
            .any(|field| package[field].get(name).is_some())
    };
    let framework = FRAMEWORKS
        .iter()
        .find(|f| f.dependency.iter().any(|d| has_dep(d)));
    let (id, name, icon, default_port, tier) = match framework {
        Some(f) => (f.id, f.name, f.icon, f.port, f.tier),
        None if has_dep("electron") => ("electron", "Electron", "nodejs", None, Tier::Frontend),
        None => ("node", "Node.js", "nodejs", None, Tier::Backend),
    };
    let label = match (tier, framework.is_some()) {
        (Tier::Frontend, _) if id != "electron" => "Frontend",
        (Tier::Backend, true) => "Server",
        _ => "App",
    };
    let (manager, lockfile) = manager(project, dir, &package);
    let mut draft = Draft::new(tier, id, label, name, icon, &dir.rel);
    draft.tech.source = match lockfile {
        Some(lockfile) => format!("{} · {lockfile}", dir.shown("package.json")),
        None => dir.shown("package.json"),
    };
    let folder = dir.rel.as_str();

    if let Some((key, text)) = ["dev", "start", "serve", "develop"]
        .iter()
        .find_map(|key| script(key).map(|text| (*key, text)))
    {
        let env_port = || {
            project
                .env_var(dir, &[".env.local", ".env"], "PORT")
                .and_then(|(_, value)| value.parse().ok())
        };
        let port = script_port(text)
            .or_else(|| (tier == Tier::Backend).then(env_port).flatten())
            .or_else(|| program_port(program(text), text))
            .or(default_port);
        let icon = if tier == Tier::Frontend {
            "globe"
        } else {
            "play"
        };
        let mut s = suggest(icon, manager.run(key), folder, why(key, text));
        s.ready = port.map_or(Wait::None, Wait::Port);
        draft.add(Role::Server, s);
    }
    if let Some(text) = script("build") {
        let s = suggest("hammer", manager.run("build"), folder, why("build", text));
        draft.add(Role::Build, s);
    }
    let test = ["test", "test:unit", "unit"]
        .iter()
        .find_map(|key| {
            script(key)
                .filter(|text| !text.contains("no test specified"))
                .map(|text| (key.to_string(), text))
        })
        .or_else(|| {
            scripts.iter().find_map(|(key, value)| {
                let text = value.as_str()?;
                matches!(program(text), "vitest" | "jest").then(|| (key.clone(), text))
            })
        });
    if let Some((key, text)) = test {
        let s = suggest("test-tube", manager.run(&key), folder, why(&key, text));
        draft.add(Role::Test, s);
    }
    if let Some((key, text)) = ["test:e2e", "e2e"]
        .iter()
        .find_map(|key| script(key).map(|text| (*key, text)))
    {
        let mut s = suggest("test-tube", manager.run(key), folder, why(key, text));
        s.sure = false;
        draft.add(Role::EndToEnd, s);
    }
    if let Some(text) = script("lint") {
        let s = suggest("wand", manager.run("lint"), folder, why("lint", text));
        draft.add(Role::Lint, s);
    }
    Some(draft)
}
