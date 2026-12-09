//! What the onboarding looks up on this Mac, each off the UI thread: Git
//! repositories in the usual folders, the agent CLIs and their sign-in, the
//! GitHub CLI's sign-in and monday.com's connection.
use super::model::Candidate;
use socode_core::provider::{self, Kind};
use std::path::{Path, PathBuf};

/// The folders searched for repositories, under the home folder.
pub(crate) const ROOTS: [&str; 3] = ["Dev", "Projects", "code"];

/// How far below a root a repository may sit (`~/Dev/_ext/orca`).
const DEPTH: usize = 2;

/// The Git repositories in `ROOTS` under `home`, then `recent` folders
/// the app already knows that are not among them, in name order per root.
pub(crate) fn candidates(home: &Path, recent: &[String]) -> Vec<Candidate> {
    let mut found = Vec::new();
    for root in ROOTS {
        let mut repos = Vec::new();
        collect_repos(&home.join(root), DEPTH, &mut repos);
        repos.sort_by_key(|path| path.to_string_lossy().to_lowercase());
        found.extend(
            repos
                .into_iter()
                .map(|path| candidate(&path, format!("~/{root}"))),
        );
    }
    for path in recent {
        let key = socode_core::files::path_key(path);
        if found
            .iter()
            .any(|c: &Candidate| socode_core::files::path_key(&c.path) == key)
            || !Path::new(path).is_dir()
        {
            continue;
        }
        found.push(candidate(Path::new(path), "Recent".into()));
    }
    found
}

fn collect_repos(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let hidden = entry.file_name().to_string_lossy().starts_with('.');
        if hidden || !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        if path.join(".git").exists() {
            out.push(path);
        } else if depth > 1 {
            collect_repos(&path, depth - 1, out);
        }
    }
}

/// A folder as the Projects step lists it.
pub(crate) fn candidate(path: &Path, note: String) -> Candidate {
    Candidate {
        path: path.to_string_lossy().into_owned(),
        name: path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default(),
        techs: techs(path),
        note,
        ticked: false,
    }
}

/// What a folder is made of, from the files at its root: bundled file icon
/// keys, at most three. The languages are the ones the rest of the app
/// finds (`code::languages`); the rest is known by a file of its own.
pub(crate) fn techs(path: &Path) -> Vec<String> {
    use socode_core::code::languages::{self, ProjectLanguage};
    const OTHERS: [(&str, &str); 5] = [
        ("manage.py", "django"),
        ("Gemfile", "ruby"),
        ("pom.xml", "java"),
        ("docker-compose.yml", "docker"),
        ("compose.yaml", "docker"),
    ];
    let written_in = languages::at(path);
    let mut techs: Vec<String> = [
        ProjectLanguage::Rust,
        ProjectLanguage::Go,
        ProjectLanguage::Node,
        ProjectLanguage::Python,
    ]
    .into_iter()
    .filter(|language| written_in.contains(*language))
    .map(|language| language.icon().to_owned())
    .collect();
    for (file, icon) in OTHERS {
        if path.join(file).exists() && !techs.iter().any(|t| t == icon) {
            techs.push(icon.into());
        }
    }
    techs.truncate(3);
    techs
}

/// An agent CLI and how far it is set up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Agent {
    pub kind: Kind,
    pub installed: bool,
    /// Signed in, as far as can be told without asking the CLI: Claude Code
    /// and Codex keep an account file; for the others an installed CLI
    /// counts.
    pub ready: bool,
    /// "signed in as me@example.com", "not signed in", "not installed".
    pub detail: String,
}

/// The agents the step lists: every installed one, then the usual ones
/// that are not installed.
pub(crate) fn agents() -> Vec<Agent> {
    const USUAL: [Kind; 6] = [
        Kind::Claude,
        Kind::Codex,
        Kind::Cursor,
        Kind::OpenCode,
        Kind::Grok,
        Kind::Devin,
    ];
    let profile = socode_core::accounts::Profile::default();
    let mut agents: Vec<Agent> = Kind::ALL
        .into_iter()
        .map(|kind| {
            let installed = provider::resolve(kind).is_some();
            let accounts = kind.subscription_usage();
            let identity = (installed && accounts)
                .then(|| profile.identity(kind))
                .flatten();
            let ready = installed && (!accounts || identity.is_some());
            let detail = if !installed {
                "not installed".to_owned()
            } else if let Some(email) = identity.as_ref().and_then(|i| i.email.clone()) {
                format!("signed in as {email}")
            } else if ready && accounts {
                "signed in".to_owned()
            } else if accounts {
                "not signed in".to_owned()
            } else {
                "installed".to_owned()
            };
            Agent {
                kind,
                installed,
                ready,
                detail,
            }
        })
        .filter(|a| a.installed || USUAL.contains(&a.kind))
        .collect();
    agents.sort_by_key(|a| !a.installed);
    agents
}

/// The GitHub CLI's sign-in: `None` without the CLI, else the login it is
/// signed in as (empty when it is signed in but did not say as whom), or
/// `Some(None)` when it is not signed in.
pub(crate) fn github() -> Option<Option<String>> {
    let gh = socode_core::scm::resolve_gui_binary("gh")?;
    let output = std::process::Command::new(gh)
        .args(["auth", "status", "--active", "--hostname", "github.com"])
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return Some(None);
    }
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Some(Some(github_login(&text)))
}

/// The login `gh auth status` names: "Logged in to github.com account
/// octocat (keyring)" gives "octocat".
fn github_login(status: &str) -> String {
    status
        .split_once(" account ")
        .and_then(|(_, rest)| rest.split_whitespace().next())
        .unwrap_or_default()
        .to_owned()
}

/// Whether monday.com is connected, from the app's data folder.
pub(crate) fn monday(data_dir: Option<PathBuf>) -> bool {
    data_dir
        .and_then(|dir| socode_core::inbox::monday::monday_status(dir).ok())
        .is_some_and(|status| status.connected)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboard_finds_repositories_two_levels_down_and_skips_the_rest() {
        let home = tempfile::tempdir().unwrap();
        let make = |path: &str| std::fs::create_dir_all(home.path().join(path)).unwrap();
        make("Dev/socode/.git");
        make("Dev/_ext/orca/.git");
        make("Dev/notes");
        make("Dev/.hidden/.git");
        make("code/tool/.git");
        std::fs::write(home.path().join("Dev/socode/Cargo.toml"), "").unwrap();
        let found = candidates(home.path(), &[]);
        let names: Vec<_> = found.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["orca", "socode", "tool"]);
        assert_eq!(found[1].techs, ["rust"]);
        assert_eq!(found[2].note, "~/code");
        assert!(found.iter().all(|c| !c.ticked));
    }

    #[test]
    fn onboard_reads_the_github_login() {
        assert_eq!(
            github_login("github.com\n  - Logged in to github.com account octocat (keyring)\n"),
            "octocat"
        );
        assert_eq!(github_login("nothing"), "");
    }
}
