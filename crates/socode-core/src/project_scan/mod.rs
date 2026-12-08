//! Reads a project's files and says what it is made of and how it runs:
//! the technologies found (Vue in `frontend/`, Django in `backend/`, …),
//! for each the commands that project runs them with (its package manager,
//! its scripts, its virtualenv, its ports), groups of servers that belong
//! together, and the databases its `.env` files, docker-compose file and
//! the user's shell set-up point at.
//!
//! The Actions menu, the New action dialog and the onboarding all show
//! what this finds. It only reads files; nothing connects or runs.
use crate::code::run::Wait;
use crate::db::source::DataSource;
use std::collections::{HashMap, HashSet};
use std::path::Path;

mod compose;
mod databases;
mod js;
mod native;
mod python;
mod runners;
#[cfg(test)]
mod tests;
mod walk;

/// Everything found in one project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scan {
    /// In the order they are best shown: servers' technologies first.
    pub technologies: Vec<Technology>,
    /// Servers that are started together, such as a database, a backend
    /// and a frontend.
    pub groups: Vec<SuggestedGroup>,
    pub databases: Vec<FoundDatabase>,
}

/// One technology in one folder of the project.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Technology {
    /// Stable within a scan: `vue`, `flask`, `django`, `fastapi`, `node`,
    /// `rust`, `go`, `compose`, `make`, …, with the folder when one
    /// technology appears in two folders (`vue:frontend`).
    pub id: String,
    /// As shown: "Vue", "Flask", "Docker Compose".
    pub name: String,
    /// A key of the bundled file icons (`assets/material-icons.json`'s
    /// `svgs`): `vue`, `python`, `django`, `docker`, `rust`, `go`,
    /// `nodejs`, `react`, `makefile`, …
    pub icon: String,
    /// The folder, relative to the project and without a trailing slash;
    /// empty for the project's root.
    pub folder: String,
    /// The files it was recognized by, as shown: "frontend/package.json ·
    /// bun.lockb".
    pub source: String,
    pub suggestions: Vec<Suggestion>,
}

/// A command the project could save as an action.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Suggestion {
    /// As the action would be called: "Frontend", "Backend tests".
    pub name: String,
    /// One of the action icons: `play`, `test-tube`, `hammer`, `rocket`,
    /// `bug`, `package`, `globe`, `database`, `wand`, `terminal`.
    pub icon: String,
    /// A shell command line, as an action runs it; may use `$PYTHON`.
    pub command: String,
    /// Relative to the project; empty for its root.
    pub folder: String,
    /// `KEY=VALUE` lines.
    pub env: String,
    /// What the process is ready at, for a server.
    pub ready: Wait,
    /// Why it is suggested, as shown: "scripts.dev runs vite".
    pub why: String,
    /// False for a guess the user should tick themselves.
    pub sure: bool,
}

/// Suggestions started together, by their names, in start order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SuggestedGroup {
    pub name: String,
    pub members: Vec<String>,
}

/// A database the project or the user's machine points at.
#[derive(Clone, Debug, PartialEq)]
pub struct FoundDatabase {
    /// Filled in as far as what was found allows; not saved yet.
    pub source: DataSource,
    /// A password found with it (in a URL), to keep in the Keychain.
    pub password: Option<String>,
    /// Where it was found, as shown: "backend/.env · DATABASE_URL",
    /// "~/.zshrc · alias db-staging".
    pub origin: String,
    /// What the source still needs before it can connect.
    pub missing: Vec<Missing>,
}

/// A field a found database lacks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Missing {
    Database,
    User,
    Password,
}

impl Missing {
    pub fn label(self) -> &'static str {
        match self {
            Missing::Database => "Database",
            Missing::User => "User",
            Missing::Password => "Password",
        }
    }
}

/// Scans `project`. `home` is where the user's shell files are read from;
/// `existing` are the data sources already saved, which are left out.
pub fn scan(project: &Path, home: &Path, existing: &[DataSource]) -> Scan {
    let mut scan = scan_project(project, existing);
    databases::add_shell(&mut scan.databases, home, existing);
    scan
}

/// What the project's own files say, without the user's shell files.
fn scan_project(root: &Path, existing: &[DataSource]) -> Scan {
    let project = walk::Project::read(root);
    let mut drafts = Vec::new();
    let mut python = python::Seen::default();
    let mut services = Vec::new();
    for dir in &project.dirs {
        drafts.extend(js::find(&project, dir));
        drafts.extend(python::find(&project, dir, &mut python));
        drafts.extend(native::go(dir));
        if let Some((draft, found)) = compose::find(&project, dir) {
            drafts.extend(draft);
            services.extend(found);
        }
        drafts.extend(runners::find(dir));
    }
    drafts.extend(native::rust(&project));
    let (technologies, tiers) = finish(drafts);
    let groups = group(&technologies, &tiers);
    let databases = databases::find(&project, root, &services, existing);
    Scan {
        technologies,
        groups,
        databases,
    }
}

/// What kind of part of the project a technology is: the order
/// technologies are shown in, and where their servers start in a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Tier {
    Frontend,
    Backend,
    Native,
    Compose,
    Runner,
}

impl Tier {
    /// Databases first, then backends, then frontends.
    fn start_order(self) -> u8 {
        match self {
            Tier::Compose => 0,
            Tier::Backend => 1,
            Tier::Native => 2,
            Tier::Frontend => 3,
            Tier::Runner => 4,
        }
    }
}

/// What a suggestion does, which its name is made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Server,
    Build,
    Test,
    EndToEnd,
    Lint,
    Migrate,
    Worker,
    /// Keeps the name it was given.
    Named,
}

/// A technology before its suggestions are named.
struct Draft {
    tier: Tier,
    /// The id before a folder is added to tell two copies apart.
    id: String,
    /// What its suggestions are called after: "Frontend", "API".
    label: String,
    tech: Technology,
    items: Vec<(Role, Suggestion)>,
}

impl Draft {
    fn new(tier: Tier, id: &str, label: &str, name: &str, icon: &str, folder: &str) -> Self {
        Draft {
            tier,
            id: id.to_owned(),
            label: label.to_owned(),
            tech: Technology {
                id: id.to_owned(),
                name: name.to_owned(),
                icon: icon.to_owned(),
                folder: folder.to_owned(),
                ..Technology::default()
            },
            items: Vec::new(),
        }
    }

    fn add(&mut self, role: Role, suggestion: Suggestion) {
        self.items.push((role, suggestion));
    }
}

/// A suggestion the scan is sure of, with no env and no ready check.
fn suggest(
    icon: &str,
    command: impl Into<String>,
    folder: &str,
    why: impl Into<String>,
) -> Suggestion {
    Suggestion {
        name: String::new(),
        icon: icon.to_owned(),
        command: command.into(),
        folder: folder.to_owned(),
        env: String::new(),
        ready: Wait::None,
        why: why.into(),
        sure: true,
    }
}

/// Orders the technologies, gives their ids and suggestions names unique
/// within the scan, and says each one's tier.
fn finish(mut drafts: Vec<Draft>) -> (Vec<Technology>, Vec<Tier>) {
    drafts.retain(|d| !d.items.is_empty());
    drafts.sort_by_key(|d| d.tier);
    let mut labels: HashMap<String, usize> = HashMap::new();
    let mut ids: HashMap<String, usize> = HashMap::new();
    for d in &drafts {
        if d.items.iter().any(|(role, _)| *role != Role::Named) {
            *labels.entry(d.label.clone()).or_default() += 1;
        }
        *ids.entry(d.id.clone()).or_default() += 1;
    }
    let mut technologies = Vec::new();
    let mut tiers = Vec::new();
    for mut d in drafts {
        let shared = labels.get(&d.label).is_some_and(|n| *n > 1);
        let label = if shared {
            let place = match d.tech.folder.rsplit('/').next() {
                Some(leaf) if !leaf.is_empty() => walk::title(leaf),
                _ => "Root".to_owned(),
            };
            format!("{place} {}", walk::lower_first(&d.label))
        } else {
            d.label.clone()
        };
        if ids.get(&d.id).is_some_and(|n| *n > 1) && !d.tech.folder.is_empty() {
            d.tech.id = format!("{}:{}", d.id, d.tech.folder);
        }
        let low = walk::lower_first(&label);
        for (role, mut suggestion) in d.items {
            suggestion.name = match role {
                Role::Server => label.clone(),
                Role::Build => format!("Build {low}"),
                Role::Test => format!("{label} tests"),
                Role::EndToEnd => format!("{label} end-to-end tests"),
                Role::Lint => format!("Lint {low}"),
                Role::Migrate if shared => format!("Migrate {low}"),
                Role::Migrate => "Migrate".to_owned(),
                Role::Worker if shared => format!("{label} worker"),
                Role::Worker => "Worker".to_owned(),
                Role::Named => suggestion.name.clone(),
            };
            d.tech.suggestions.push(suggestion);
        }
        tiers.push(d.tier);
        technologies.push(d.tech);
    }
    // A name two suggestions share ("Go tests" of two modules) gets each
    // one's folder; whatever is still taken then gets a number.
    let mut counts: HashMap<String, usize> = HashMap::new();
    for s in technologies.iter().flat_map(|t| &t.suggestions) {
        *counts.entry(s.name.clone()).or_default() += 1;
    }
    let mut used = HashSet::new();
    for s in technologies.iter_mut().flat_map(|t| &mut t.suggestions) {
        let leaf = s.folder.rsplit('/').next().unwrap_or("");
        if counts.get(&s.name).is_some_and(|n| *n > 1) && !leaf.is_empty() {
            s.name = format!("{} ({leaf})", s.name);
        }
        s.name = unique(std::mem::take(&mut s.name), &s.folder, &mut used);
    }
    (technologies, tiers)
}

/// `name`, or with its folder or a number when it is taken.
fn unique(name: String, folder: &str, used: &mut HashSet<String>) -> String {
    if used.insert(name.clone()) {
        return name;
    }
    if !folder.is_empty() {
        let with_folder = format!("{name} ({folder})");
        if used.insert(with_folder.clone()) {
            return with_folder;
        }
    }
    (2..)
        .map(|n| format!("{name} {n}"))
        .find(|candidate| used.insert(candidate.clone()))
        .unwrap_or(name)
}

/// "Full stack" when two or more servers were found: databases first,
/// then backends, then frontends.
fn group(technologies: &[Technology], tiers: &[Tier]) -> Vec<SuggestedGroup> {
    let mut servers = Vec::new();
    for (index, (tech, tier)) in technologies.iter().zip(tiers).enumerate() {
        for suggestion in &tech.suggestions {
            if suggestion.sure && matches!(suggestion.ready, Wait::Port(_)) {
                servers.push((tier.start_order(), index, suggestion.name.clone()));
            }
        }
    }
    if servers.len() < 2 {
        return Vec::new();
    }
    servers.sort_by_key(|(order, index, _)| (*order, *index));
    vec![SuggestedGroup {
        name: "Full stack".to_owned(),
        members: servers.into_iter().map(|(_, _, name)| name).collect(),
    }]
}
