//! Rust (Cargo packages and workspaces) and Go (modules and their `cmd/`
//! programs).
use super::walk::{join, Dir, Project};
use super::{suggest, Draft, Role, Tier};

/// At most this many programs are suggested for one workspace or module.
const MAX_PROGRAMS: usize = 8;

/// One `Cargo.toml`.
struct Package {
    folder: String,
    name: Option<String>,
    is_workspace: bool,
    /// `package.workspace`: where its workspace is, relative to the project.
    workspace: Option<String>,
    /// Its programs, and whether each is the one people run.
    bins: Vec<(String, bool)>,
}

fn package(dir: &Dir) -> Option<Package> {
    let manifest: toml::Value = dir.read("Cargo.toml")?.parse().ok()?;
    let name = manifest
        .get("package")
        .and_then(|p| p.get("name"))
        .and_then(|n| n.as_str())
        .map(str::to_owned);
    let workspace = manifest
        .get("package")
        .and_then(|p| p.get("workspace"))
        .and_then(|w| w.as_str())
        .map(|path| normalize(&join(&dir.rel, path)));
    let mut bins = Vec::new();
    if let Some(name) = &name {
        let src = dir.path.join("src");
        let has_main = src.join("main.rs").is_file();
        if has_main {
            bins.push((name.clone(), true));
        }
        let declared: Vec<String> = manifest
            .get("bin")
            .and_then(|b| b.as_array())
            .map(|list| {
                list.iter()
                    .filter_map(|b| b.get("name").and_then(|n| n.as_str()).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        // A program named after its package is the one people run; the
        // others are usually helpers.
        for bin in declared {
            if !bins.iter().any(|(b, _)| *b == bin) {
                let main = bin == *name;
                bins.push((bin, main));
            }
        }
        if let Ok(entries) = std::fs::read_dir(src.join("bin")) {
            for entry in entries.flatten().take(MAX_PROGRAMS) {
                let file = entry.file_name().to_string_lossy().into_owned();
                let Some(bin) = file.strip_suffix(".rs") else {
                    continue;
                };
                if !bins.iter().any(|(b, _)| b == bin) {
                    bins.push((bin.to_owned(), false));
                }
            }
        }
    }
    Some(Package {
        folder: dir.rel.clone(),
        name,
        is_workspace: manifest.get("workspace").is_some(),
        workspace,
        bins,
    })
}

/// `a/b/../c` → `a/c`.
fn normalize(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    parts.join("/")
}

/// One technology per workspace (or lone package), its programs run from
/// the workspace's folder.
pub(super) fn rust(project: &Project) -> Vec<Draft> {
    let packages: Vec<Package> = project.dirs.iter().filter_map(package).collect();
    let workspaces: Vec<&str> = packages
        .iter()
        .filter(|p| p.is_workspace)
        .map(|p| p.folder.as_str())
        .collect();
    let mut roots: Vec<(String, Vec<&Package>)> = Vec::new();
    for package in &packages {
        let root = if package.is_workspace {
            package.folder.clone()
        } else if let Some(path) = package
            .workspace
            .as_ref()
            .filter(|w| workspaces.contains(&w.as_str()))
        {
            path.clone()
        } else {
            workspaces
                .iter()
                .filter(|w| w.is_empty() || package.folder.starts_with(&format!("{w}/")))
                .max_by_key(|w| w.len())
                .map(|w| w.to_string())
                .unwrap_or_else(|| package.folder.clone())
        };
        match roots.iter_mut().find(|(r, _)| *r == root) {
            Some((_, members)) => members.push(package),
            None => roots.push((root, vec![package])),
        }
    }
    let nextest = |folder: &str| {
        project
            .up(folder)
            .into_iter()
            .any(|d| d.path.join(".config/nextest.toml").is_file())
    };
    let mut drafts = Vec::new();
    for (root, members) in roots {
        let mut draft = Draft::new(Tier::Native, "rust", "Rust", "Rust", "rust", &root);
        let manifest = join(&root, "Cargo.toml");
        let crates = members.iter().filter(|m| m.name.is_some()).count();
        draft.tech.source = if crates > 1 {
            format!("{manifest} · {crates} crates")
        } else {
            manifest.clone()
        };
        let mut programs: Vec<(&Package, &String, bool)> = members
            .iter()
            .flat_map(|m| m.bins.iter().map(move |(bin, sure)| (*m, bin, *sure)))
            .take(MAX_PROGRAMS)
            .collect();
        programs.sort_by_key(|(_, _, sure)| !sure);
        let lone = programs.len() == 1 && programs[0].0.folder == root;
        for (package, bin, sure) in &programs {
            let name = package.name.as_deref().unwrap_or_default();
            let command = if lone {
                "cargo run".to_owned()
            } else if *bin == name {
                format!("cargo run -p {name}")
            } else {
                format!("cargo run -p {name} --bin {bin}")
            };
            let why = format!(
                "{} has a program {bin}",
                join(&package.folder, "Cargo.toml")
            );
            let mut s = suggest("play", command, &root, why);
            s.name = format!("Run {bin}");
            s.sure = *sure;
            draft.add(Role::Named, s);
        }
        let mut s = if nextest(&root) {
            suggest(
                "test-tube",
                "cargo nextest run",
                &root,
                ".config/nextest.toml",
            )
        } else {
            suggest("test-tube", "cargo test", &root, manifest)
        };
        s.name = "Rust tests".to_owned();
        draft.add(Role::Named, s);
        drafts.push(draft);
    }
    drafts
}

/// A Go module: `go run` for each program in `cmd/`, or the module itself.
pub(super) fn go(dir: &Dir) -> Option<Draft> {
    let text = dir.read("go.mod")?;
    let module = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("module "))
        .map(|m| m.trim().trim_matches('"').to_owned())
        .unwrap_or_default();
    let leaf = module.rsplit('/').next().unwrap_or("").to_owned();
    let folder = dir.rel.as_str();
    let mut draft = Draft::new(Tier::Native, "go", "Go", "Go", "go", folder);
    draft.tech.source = dir.shown("go.mod");
    let mut programs = Vec::new();
    let entries = dir
        .has_dir("cmd")
        .then(|| std::fs::read_dir(dir.path.join("cmd")).ok())
        .flatten();
    if let Some(entries) = entries {
        for entry in entries.flatten() {
            let has_go = std::fs::read_dir(entry.path()).is_ok_and(|files| {
                files
                    .flatten()
                    .any(|f| f.file_name().to_string_lossy().ends_with(".go"))
            });
            if has_go {
                programs.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    programs.sort();
    for program in programs.into_iter().take(MAX_PROGRAMS) {
        let why = format!("cmd/{program}");
        let mut s = suggest("play", format!("go run ./cmd/{program}"), folder, why);
        s.name = format!("Run {program}");
        draft.add(Role::Named, s);
    }
    if draft.items.is_empty() && dir.has("main.go") {
        let name = if leaf.is_empty() { "Go" } else { &leaf };
        let mut s = suggest("play", "go run .", folder, "main.go");
        s.name = format!("Run {name}");
        draft.add(Role::Named, s);
    }
    let mut s = suggest("test-tube", "go test ./...", folder, "go.mod");
    s.name = "Go tests".to_owned();
    draft.add(Role::Named, s);
    Some(draft)
}
