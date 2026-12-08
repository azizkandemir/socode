//! Lists the project's folders, the root and two levels down, and reads
//! the small files the scan looks at.
use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// Folders never walked into: dependencies, build output and caches.
/// Hidden folders (`.git`, `.venv`, `.next`, …) are skipped too.
const SKIP: [&str; 12] = [
    "node_modules",
    "target",
    "dist",
    "build",
    "venv",
    "__pycache__",
    "vendor",
    "site-packages",
    "coverage",
    "bower_components",
    "Pods",
    "DerivedData",
];

/// How deep the walk goes below the root.
const DEPTH: usize = 2;
/// At most this many folders are listed, and this many entries read from
/// one folder, so a huge tree stays quick.
const MAX_DIRS: usize = 400;
const MAX_ENTRIES: usize = 2_000;
/// Files larger than this are never read.
const MAX_FILE: u64 = 256 * 1024;

/// One listed folder.
pub(super) struct Dir {
    /// Relative to the project, without a trailing slash; empty for the root.
    pub rel: String,
    pub path: PathBuf,
    pub files: BTreeSet<String>,
    /// Every folder in it, the skipped ones too.
    pub dirs: BTreeSet<String>,
}

impl Dir {
    pub fn has(&self, name: &str) -> bool {
        self.files.contains(name)
    }

    pub fn has_dir(&self, name: &str) -> bool {
        self.dirs.contains(name)
    }

    /// `name` as shown, relative to the project.
    pub fn shown(&self, name: &str) -> String {
        join(&self.rel, name)
    }

    pub fn read(&self, name: &str) -> Option<String> {
        if self.has(name) {
            read_small(&self.path.join(name))
        } else {
            None
        }
    }

    /// The last part of the folder's path; empty for the root.
    pub fn leaf(&self) -> &str {
        self.rel.rsplit('/').next().unwrap_or("")
    }
}

/// The listed folders of a project, parents before their children.
pub(super) struct Project {
    pub dirs: Vec<Dir>,
}

impl Project {
    pub fn read(root: &Path) -> Self {
        let mut dirs = Vec::new();
        let mut queue = VecDeque::from([(String::new(), root.to_path_buf(), 0usize)]);
        while let Some((rel, path, depth)) = queue.pop_front() {
            if dirs.len() >= MAX_DIRS {
                break;
            }
            let Ok(entries) = std::fs::read_dir(&path) else {
                continue;
            };
            let mut dir = Dir {
                rel,
                path,
                files: BTreeSet::new(),
                dirs: BTreeSet::new(),
            };
            let mut walk_into = Vec::new();
            for entry in entries.flatten().take(MAX_ENTRIES) {
                let Ok(name) = entry.file_name().into_string() else {
                    continue;
                };
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                let (is_dir, linked) = if kind.is_symlink() {
                    match std::fs::metadata(entry.path()) {
                        Ok(meta) => (meta.is_dir(), true),
                        Err(_) => continue,
                    }
                } else {
                    (kind.is_dir(), false)
                };
                if !is_dir {
                    dir.files.insert(name);
                    continue;
                }
                if !linked
                    && depth < DEPTH
                    && !name.starts_with('.')
                    && !SKIP.contains(&name.as_str())
                    && !entry.path().join("pyvenv.cfg").exists()
                {
                    walk_into.push(name.clone());
                }
                dir.dirs.insert(name);
            }
            walk_into.sort();
            for name in walk_into {
                queue.push_back((join(&dir.rel, &name), dir.path.join(&name), depth + 1));
            }
            dirs.push(dir);
        }
        Project { dirs }
    }

    pub fn dir(&self, rel: &str) -> Option<&Dir> {
        self.dirs.iter().find(|d| d.rel == rel)
    }

    /// `rel` and the listed folders above it, nearest first.
    pub fn up(&self, rel: &str) -> Vec<&Dir> {
        let mut found = Vec::new();
        let mut at = rel;
        loop {
            if let Some(dir) = self.dir(at) {
                found.push(dir);
            }
            if at.is_empty() {
                break;
            }
            at = at.rsplit_once('/').map(|(parent, _)| parent).unwrap_or("");
        }
        found
    }

    /// The variables of a dotenv file in `dir`, in file order.
    pub fn env(&self, dir: &Dir, file: &str) -> Vec<(String, String)> {
        dir.read(file)
            .map(|text| parse_env(&text))
            .unwrap_or_default()
    }

    /// A variable from the first of `files` in `dir` that sets it.
    pub fn env_var(&self, dir: &Dir, files: &[&str], key: &str) -> Option<(String, String)> {
        files.iter().find_map(|file| {
            self.env(dir, file)
                .into_iter()
                .find(|(k, _)| k == key)
                .map(|(_, value)| (file.to_string(), value))
        })
    }
}

pub(super) fn read_small(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// `name` inside `folder`, both relative.
pub(super) fn join(folder: &str, name: &str) -> String {
    if folder.is_empty() {
        name.to_owned()
    } else {
        format!("{folder}/{name}")
    }
}

/// `KEY=value` lines, with `export`, quotes and comments taken off and
/// `${KEY}` filled in from the lines above.
pub(super) fn parse_env(text: &str) -> Vec<(String, String)> {
    let mut vars: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line);
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if key.is_empty() || !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            continue;
        }
        let value = value.trim();
        let value = if let Some(rest) = value.strip_prefix('\'') {
            rest.split('\'').next().unwrap_or("").to_owned()
        } else {
            let raw = if let Some(rest) = value.strip_prefix('"') {
                rest.split('"').next().unwrap_or("")
            } else {
                value.split(" #").next().unwrap_or("").trim()
            };
            let known = |name: &str| {
                vars.iter()
                    .rev()
                    .find(|(k, _)| k == name)
                    .map(|(_, v)| v.clone())
            };
            expand(raw, &known).0
        };
        vars.push((key.to_owned(), value));
    }
    vars
}

/// Fills in `${NAME}`, `${NAME:-default}` and `$NAME`; says whether every
/// variable was known (or had a default).
pub(super) fn expand(text: &str, lookup: &dyn Fn(&str) -> Option<String>) -> (String, bool) {
    if !text.contains('$') {
        return (text.to_owned(), true);
    }
    let mut out = String::new();
    let mut known = true;
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(after) = after.strip_prefix('$') {
            out.push('$');
            rest = after;
        } else if let Some(inner) = after.strip_prefix('{') {
            let Some(end) = inner.find('}') else {
                out.push_str(&rest[at..]);
                rest = "";
                break;
            };
            let body = &inner[..end];
            let (name, default) = match body.find([':', '-', '?']) {
                Some(cut) => {
                    let op = body[cut..].trim_start_matches(':');
                    let default = op.strip_prefix('-').map(str::to_owned);
                    (&body[..cut], default)
                }
                None => (body, None),
            };
            match lookup(name).filter(|v| !v.is_empty()).or(default) {
                Some(value) => out.push_str(&value),
                None => known = false,
            }
            rest = &inner[end + 1..];
        } else {
            let end = after
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
                .unwrap_or(after.len());
            if end == 0 {
                out.push('$');
            } else {
                match lookup(&after[..end]) {
                    Some(value) => out.push_str(&value),
                    None => known = false,
                }
            }
            rest = &after[end..];
        }
    }
    out.push_str(rest);
    (out, known)
}

/// "frontend" → "Frontend".
pub(super) fn title(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// "Frontend" → "frontend", but "API" stays.
pub(super) fn lower_first(text: &str) -> String {
    let mut chars = text.chars();
    let Some(first) = chars.next() else {
        return String::new();
    };
    match chars.clone().next() {
        Some(second) if second.is_uppercase() => text.to_owned(),
        _ => first.to_lowercase().chain(chars).collect(),
    }
}
