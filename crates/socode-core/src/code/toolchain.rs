//! Where a checkout's tools are: its Python interpreter, and the language
//! servers and debug adapters installed for it, in its virtual environment,
//! in a Node package's `node_modules/.bin`, where `go install` puts programs
//! or on the path. Nothing is downloaded from here; a tool that is not found
//! is reported by name, and `code::tools` has the command that installs it
//! for when the user asks.
use crate::terminal_setup::{find_venv, TerminalSetup, Venv};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Toolchain {
    /// The checkout's virtual environment, if it has one.
    pub venv: Option<PathBuf>,
    /// The `PATH` tools are looked up in, the venv's `bin` first.
    pub search_path: String,
    /// The project's terminal environment, `PATH` included, for a child process.
    pub environment: Vec<(String, String)>,
}

fn bin_folder() -> &'static str {
    if cfg!(windows) {
        "Scripts"
    } else {
        "bin"
    }
}

fn executable(folder: &Path, name: &str) -> Option<PathBuf> {
    let plain = folder.join(name);
    if plain.is_file() {
        return Some(plain);
    }
    if cfg!(windows) {
        for extension in ["exe", "cmd", "bat"] {
            let path = folder.join(format!("{name}.{extension}"));
            if path.is_file() {
                return Some(path);
            }
        }
    }
    None
}

impl Toolchain {
    /// The toolchain of `folder`, a checkout of `project`. The project's
    /// terminal setup names the venv; with none named, `.venv` and `venv`
    /// are still looked for, since an editor needs the interpreter even when
    /// terminals do not activate it.
    pub fn for_folder(setup: &TerminalSetup, folder: &Path, project: &Path) -> Self {
        Self::with_search_path(setup, folder, project, &crate::scm::terminal_search_path())
    }

    pub fn with_search_path(
        setup: &TerminalSetup,
        folder: &Path,
        project: &Path,
        search_path: &str,
    ) -> Self {
        let launch = setup.launch(folder, project);
        let venv = launch
            .venv
            .clone()
            .or_else(|| find_venv(&Venv::Auto, folder, project));
        let mut environment = launch.process_environment(search_path);
        let mut search_path = environment
            .iter()
            .find(|(key, _)| key == "PATH")
            .map_or_else(|| search_path.to_string(), |(_, value)| value.clone());
        if let Some(venv) = &venv {
            let bin = venv.join(bin_folder());
            let already = std::env::split_paths(&search_path)
                .next()
                .is_some_and(|first| first == bin);
            if !already {
                let mut parts = vec![bin];
                parts.extend(std::env::split_paths(&search_path));
                if let Ok(joined) = std::env::join_paths(parts) {
                    search_path = joined.to_string_lossy().into_owned();
                }
            }
            if !environment.iter().any(|(key, _)| key == "VIRTUAL_ENV") {
                environment.push(("VIRTUAL_ENV".into(), venv.to_string_lossy().into_owned()));
            }
        }
        environment.retain(|(key, _)| key != "PATH");
        environment.push(("PATH".into(), search_path.clone()));
        Self {
            venv,
            search_path,
            environment,
        }
    }

    /// The project virtual environment's interpreter, without falling back to PATH.
    pub fn venv_python(&self) -> Option<PathBuf> {
        ["python", "python3"].iter().find_map(|name| {
            self.venv
                .as_ref()
                .and_then(|venv| executable(&venv.join(bin_folder()), name))
        })
    }

    /// The interpreter: the venv's, else the first `python3` or `python` on the path.
    pub fn python(&self) -> Option<PathBuf> {
        self.venv_python()
            .or_else(|| self.tool(None, "python3"))
            .or_else(|| self.tool(None, "python"))
    }

    /// A tool by name: the path the user set, then the venv, then the path.
    pub fn tool(&self, explicit: Option<&Path>, name: &str) -> Option<PathBuf> {
        if let Some(path) = explicit {
            return path.is_file().then(|| path.to_path_buf());
        }
        std::env::split_paths(&self.search_path).find_map(|folder| executable(&folder, name))
    }

    /// A variable of the project's terminal environment, else the app's own.
    pub fn variable(&self, name: &str) -> Option<String> {
        (self.environment.iter())
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.clone())
            .or_else(|| std::env::var(name).ok())
            .filter(|value| !value.is_empty())
    }

    /// A tool a Node package installs: in `node_modules/.bin` of `folder` or
    /// of a folder above it, no further up than the repository's top, then
    /// as any other tool.
    pub fn node_tool(&self, folder: &Path, name: &str) -> Option<PathBuf> {
        for at in folder.ancestors() {
            if let Some(found) = executable(&at.join("node_modules").join(".bin"), name) {
                return Some(found);
            }
            if at.join(".git").exists() {
                break;
            }
        }
        self.tool(None, name)
    }

    /// A tool `go install` builds: on the path, else in `GOBIN`, in the
    /// `bin` of each `GOPATH` entry, or in `~/go/bin`, which is where it
    /// lands when none of those is set and is rarely on the path.
    pub fn go_tool(&self, name: &str) -> Option<PathBuf> {
        if let Some(found) = self.tool(None, name) {
            return Some(found);
        }
        let mut folders: Vec<PathBuf> = Vec::new();
        folders.extend(self.variable("GOBIN").map(PathBuf::from));
        if let Some(paths) = self.variable("GOPATH") {
            folders.extend(std::env::split_paths(&paths).map(|path| path.join("bin")));
        }
        folders.extend(crate::accounts::home().map(|home| home.join("go").join("bin")));
        folders.iter().find_map(|folder| executable(folder, name))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "").unwrap();
    }

    #[test]
    fn the_venv_comes_before_the_path() {
        let root = tempfile::tempdir().unwrap();
        let project = root.path().join("project");
        let elsewhere = root.path().join("elsewhere");
        touch(&project.join(".venv/bin/activate"));
        touch(&project.join(".venv/bin/python"));
        touch(&project.join(".venv/bin/ruff"));
        touch(&elsewhere.join("ruff"));
        touch(&elsewhere.join("gopls"));
        let toolchain = Toolchain::with_search_path(
            &TerminalSetup::default(),
            &project,
            &project,
            &elsewhere.to_string_lossy(),
        );
        assert_eq!(toolchain.venv, Some(project.join(".venv")));
        assert_eq!(toolchain.python(), Some(project.join(".venv/bin/python")));
        assert_eq!(
            toolchain.tool(None, "ruff"),
            Some(project.join(".venv/bin/ruff"))
        );
        assert_eq!(toolchain.tool(None, "gopls"), Some(elsewhere.join("gopls")));
        assert_eq!(toolchain.tool(None, "absent"), None);
        assert_eq!(
            toolchain.tool(Some(&elsewhere.join("ruff")), "ruff"),
            Some(elsewhere.join("ruff"))
        );
        assert_eq!(
            toolchain.tool(Some(&elsewhere.join("absent")), "ruff"),
            None
        );
        assert!(toolchain
            .environment
            .iter()
            .any(|(key, value)| key == "PATH" && value == &toolchain.search_path));
    }

    #[test]
    fn node_and_go_tools_are_found_where_their_installers_put_them() {
        let root = tempfile::tempdir().unwrap();
        let repo = root.path().join("repo");
        let package = repo.join("web/app");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        touch(&root.path().join("node_modules/.bin/vtsls"));
        touch(&repo.join("node_modules/.bin/vue-language-server"));
        touch(&package.join("node_modules/.bin/vtsls"));
        touch(&root.path().join("path/gopls"));
        touch(&root.path().join("gobin/dlv"));
        touch(&root.path().join("gopath/bin/staticcheck"));
        let mut toolchain = Toolchain {
            venv: None,
            search_path: root.path().join("path").to_string_lossy().into_owned(),
            environment: vec![
                (
                    "GOBIN".into(),
                    root.path().join("gobin").to_string_lossy().into_owned(),
                ),
                (
                    "GOPATH".into(),
                    root.path().join("gopath").to_string_lossy().into_owned(),
                ),
            ],
        };
        // The nearest package first, then the folders above it.
        assert_eq!(
            toolchain.node_tool(&package.join("src"), "vtsls"),
            Some(package.join("node_modules/.bin/vtsls"))
        );
        assert_eq!(
            toolchain.node_tool(&package, "vue-language-server"),
            Some(repo.join("node_modules/.bin/vue-language-server"))
        );
        // Never above the repository's top.
        assert_eq!(toolchain.node_tool(&repo.join("docs"), "vtsls"), None);
        assert_eq!(
            toolchain.go_tool("gopls"),
            Some(root.path().join("path/gopls"))
        );
        assert_eq!(
            toolchain.go_tool("dlv"),
            Some(root.path().join("gobin/dlv"))
        );
        assert_eq!(
            toolchain.go_tool("staticcheck"),
            Some(root.path().join("gopath/bin/staticcheck"))
        );
        toolchain.environment.clear();
        assert_eq!(toolchain.variable("GOBIN_OF_NOBODY"), None);
    }

    #[test]
    fn without_a_venv_the_path_is_used() {
        let root = tempfile::tempdir().unwrap();
        touch(&root.path().join("bin/python3"));
        let toolchain = Toolchain::with_search_path(
            &TerminalSetup::default(),
            root.path(),
            root.path(),
            &root.path().join("bin").to_string_lossy(),
        );
        assert_eq!(toolchain.venv, None);
        assert_eq!(toolchain.venv_python(), None);
        assert_eq!(toolchain.python(), Some(root.path().join("bin/python3")));
    }
}
