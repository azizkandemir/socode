//! What a project is written in, going by the files in its folder. This is
//! the one place that reads those signs: the tools a project is told about,
//! the settings pages its menu lists and the icons a folder is shown with
//! all ask here.
//!
//! A project is a set of languages, not one: a repository often keeps a
//! Python service beside a Vue front end. Detection can be wrong either way
//! (a Rust project with one helper script is "Python" too), so a project
//! may say for itself which languages count (`Languages::with`).
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum ProjectLanguage {
    Python,
    Go,
    /// Node.js, TypeScript and JavaScript: a `package.json`.
    Node,
    /// Vue among a package's dependencies. Never without `Node`.
    Vue,
    Rust,
}

impl ProjectLanguage {
    pub const ALL: [ProjectLanguage; 5] = [
        ProjectLanguage::Python,
        ProjectLanguage::Go,
        ProjectLanguage::Node,
        ProjectLanguage::Vue,
        ProjectLanguage::Rust,
    ];

    /// Stable: what a project's choice is saved under.
    pub fn id(self) -> &'static str {
        match self {
            ProjectLanguage::Python => "python",
            ProjectLanguage::Go => "go",
            ProjectLanguage::Node => "node",
            ProjectLanguage::Vue => "vue",
            ProjectLanguage::Rust => "rust",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            ProjectLanguage::Python => "Python",
            ProjectLanguage::Go => "Go",
            ProjectLanguage::Node => "Node.js",
            ProjectLanguage::Vue => "Vue",
            ProjectLanguage::Rust => "Rust",
        }
    }

    /// A key of the bundled file icons.
    pub fn icon(self) -> &'static str {
        match self {
            ProjectLanguage::Python => "python",
            ProjectLanguage::Go => "go",
            ProjectLanguage::Node => "nodejs",
            ProjectLanguage::Vue => "vue",
            ProjectLanguage::Rust => "rust",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|language| language.id() == id)
    }

    fn bit(self) -> u8 {
        1 << self as u8
    }
}

/// A set of languages.
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Languages(u8);

impl std::fmt::Debug for Languages {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

impl FromIterator<ProjectLanguage> for Languages {
    fn from_iter<T: IntoIterator<Item = ProjectLanguage>>(languages: T) -> Self {
        let mut set = Self::default();
        for language in languages {
            set.set(language, true);
        }
        set
    }
}

/// What a project chose, by `ProjectLanguage::id`: `true` for a language
/// that counts whatever the folder shows, `false` for one that does not.
pub type Choices = BTreeMap<String, bool>;

impl Languages {
    pub fn contains(self, language: ProjectLanguage) -> bool {
        self.0 & language.bit() != 0
    }

    pub fn set(&mut self, language: ProjectLanguage, on: bool) {
        match on {
            true => self.0 |= language.bit(),
            false => self.0 &= !language.bit(),
        }
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = ProjectLanguage> {
        (ProjectLanguage::ALL.into_iter()).filter(move |language| self.contains(*language))
    }

    /// Whether any of `languages` is in the set; true for none, which is
    /// how something for every project says so.
    pub fn any_of(self, languages: &[ProjectLanguage]) -> bool {
        languages.is_empty() || languages.iter().any(|language| self.contains(*language))
    }

    /// These languages as the project corrected them. Vue goes with Node:
    /// a project that is not Node's is not Vue's either.
    pub fn with(mut self, choices: &Choices) -> Self {
        for (id, on) in choices {
            if let Some(language) = ProjectLanguage::from_id(id) {
                self.set(language, *on);
            }
        }
        if !self.contains(ProjectLanguage::Node) {
            self.set(ProjectLanguage::Vue, false);
        }
        self
    }
}

/// The files that name a Python project.
pub const PYTHON_MARKERS: [&str; 5] = [
    "pyproject.toml",
    "setup.py",
    "setup.cfg",
    "requirements.txt",
    "Pipfile",
];

/// How many entries of a folder are looked at.
const ENTRIES: usize = 200;

/// A folder of scripts names no project, and is Python all the same.
fn python_files(folder: &Path) -> bool {
    let inside = std::fs::read_dir(folder).into_iter().flatten().flatten();
    (inside.take(ENTRIES)).any(|entry| entry.path().extension().is_some_and(|kind| kind == "py"))
}

/// What the files of `folder` itself show: the files that name a Python
/// project or Python files themselves, a `go.mod`, a `Cargo.toml`, a
/// `package.json`, and Vue among that package's dependencies.
pub fn at(folder: &Path) -> Languages {
    let has = |name: &str| folder.join(name).exists();
    let mut found = Languages::default();
    if PYTHON_MARKERS.iter().any(|name| has(name)) || python_files(folder) {
        found.set(ProjectLanguage::Python, true);
    }
    found.set(ProjectLanguage::Go, has("go.mod"));
    found.set(ProjectLanguage::Rust, has("Cargo.toml"));
    if has("package.json") {
        found.set(ProjectLanguage::Node, true);
        let package = std::fs::read_to_string(folder.join("package.json")).unwrap_or_default();
        let vue = package.contains("\"vue\"") || package.contains("\"nuxt\"");
        found.set(ProjectLanguage::Vue, vue);
    }
    found
}

/// What a project in `folder` is written in, going by the folder and the
/// folders right inside it (a repository often keeps its web and its
/// service side by side). Reads the disk: keep the answer.
pub fn detect(folder: &Path) -> Languages {
    let mut found = at(folder);
    let inside = std::fs::read_dir(folder).into_iter().flatten().flatten();
    for entry in inside.take(ENTRIES) {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let skipped =
            name.starts_with('.') || matches!(&*name, "node_modules" | "vendor" | "target");
        if !skipped && entry.path().is_dir() {
            found.0 |= at(&entry.path()).0;
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(root: &Path, file: &str, text: &str) {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn set(languages: &[ProjectLanguage]) -> Languages {
        languages.iter().copied().collect()
    }

    #[test]
    fn a_project_is_every_language_its_folders_show() {
        use ProjectLanguage::*;
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        assert_eq!(detect(root), Languages::default());

        write(root, "Cargo.toml", "[package]\nname = \"app\"\n");
        assert_eq!(detect(root), set(&[Rust]));

        // The folders right inside count, deeper ones and tool folders do not.
        write(root, "api/requirements.txt", "flask\n");
        write(root, "web/package.json", r#"{"dependencies":{"vue":"3"}}"#);
        write(root, "web/admin/go.mod", "module example.com/admin\n");
        write(root, "node_modules/left/package.json", "{}");
        write(root, ".cache/tool.py", "");
        assert_eq!(detect(root), set(&[Python, Node, Vue, Rust]));
        assert_eq!(at(root), set(&[Rust]));

        // Scripts without a project file are Python too.
        let scripts = tempfile::tempdir().unwrap();
        write(scripts.path(), "tool.py", "");
        assert_eq!(detect(scripts.path()), set(&[Python]));

        // A package without Vue is Node only.
        let plain = tempfile::tempdir().unwrap();
        write(plain.path(), "package.json", r#"{"name":"cli"}"#);
        assert_eq!(detect(plain.path()), set(&[Node]));
    }

    #[test]
    fn a_project_corrects_what_its_folder_shows() {
        use ProjectLanguage::*;
        let found = set(&[Python, Node, Vue, Rust]);
        let choices: Choices = [("python", false), ("go", true), ("unknown", true)]
            .into_iter()
            .map(|(id, on)| (id.to_owned(), on))
            .collect();
        assert_eq!(found.with(&choices), set(&[Go, Node, Vue, Rust]));
        // Vue leaves with Node.
        let no_node: Choices = [("node".to_owned(), false)].into();
        assert_eq!(found.with(&no_node), set(&[Python, Rust]));
        assert_eq!(found.with(&Choices::new()), found);

        assert!(found.any_of(&[]));
        assert!(found.any_of(&[Go, Python]));
        assert!(!found.any_of(&[Go]));
        for language in ProjectLanguage::ALL {
            assert_eq!(ProjectLanguage::from_id(language.id()), Some(language));
        }
    }
}
