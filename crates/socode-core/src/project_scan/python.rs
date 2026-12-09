//! Python: Django, Flask and FastAPI apps, pytest and Celery, run with the
//! project's virtualenv as `$PYTHON`.
use super::walk::{join, Dir, Project};
use super::{suggest, Draft, Role, Tier};
use crate::code::environments;
use crate::code::run::Wait;
use regex::Regex;
use std::collections::HashSet;
use std::sync::LazyLock;

/// Python projects found so far and the app files they claimed, so a
/// folder inside one is not found again.
#[derive(Default)]
pub(super) struct Seen {
    roots: Vec<String>,
    files: HashSet<String>,
}

impl Seen {
    fn inside(&self, rel: &str) -> bool {
        self.roots
            .iter()
            .any(|root| root.is_empty() || rel.starts_with(&format!("{root}/")))
    }
}

/// Files that make a folder a Python project.
const MARKERS: [&str; 9] = [
    "manage.py",
    "pyproject.toml",
    "requirements.txt",
    "requirements-dev.txt",
    "setup.py",
    "setup.cfg",
    "Pipfile",
    "pytest.ini",
    "conftest.py",
];

/// Where an app is usually created.
const APP_FILES: [&str; 9] = [
    "app.py",
    "main.py",
    "wsgi.py",
    "asgi.py",
    "server.py",
    "run.py",
    "application.py",
    "api.py",
    "__init__.py",
];

static FASTAPI: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*(\w+)\s*(?::\s*\w+\s*)?=\s*FastAPI\(").unwrap());
static FLASK: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bFlask\(\s*__name__").unwrap());
static FACTORY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^def create_app\(").unwrap());
static CELERY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bCelery\(").unwrap());
static RUN_PORT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"uvicorn\.run\([^)]*\bport\s*=\s*(\d{2,5})").unwrap());
static SETTINGS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"DJANGO_SETTINGS_MODULE['"]\s*,\s*['"]([\w.]+)['"]"#).unwrap());

/// A Python file of the folder or of a package right inside it.
struct Source {
    /// Relative to the folder: `app.py`, `app/main.py`.
    file: String,
    /// As `python -m` and `--app` take it: `app`, `app.main`.
    module: String,
    text: String,
}

fn sources(dir: &Dir) -> Vec<Source> {
    let mut found = Vec::new();
    for file in APP_FILES {
        if file == "__init__.py" {
            continue;
        }
        if let Some(text) = dir.read(file) {
            let module = file.trim_end_matches(".py").to_owned();
            found.push(Source {
                file: file.to_owned(),
                module,
                text,
            });
        }
    }
    let packages = dir
        .dirs
        .iter()
        .filter(|name| !name.starts_with('.') && !name.starts_with("test"))
        .filter(|name| dir.path.join(name).join("__init__.py").is_file())
        .take(30);
    for package in packages {
        for file in APP_FILES {
            let path = dir.path.join(package).join(file);
            let Some(text) = super::walk::read_small(&path) else {
                continue;
            };
            let module = if file == "__init__.py" {
                package.clone()
            } else {
                format!("{package}.{}", file.trim_end_matches(".py"))
            };
            found.push(Source {
                file: format!("{package}/{file}"),
                module,
                text,
            });
        }
    }
    found
}

/// The virtualenv's folder as shown, in the folder or above it.
fn venv(project: &Project, dir: &Dir) -> Option<String> {
    for at in project.up(&dir.rel) {
        for name in [".venv", "venv", "env"] {
            let folder = at.path.join(name);
            if at.has_dir(name)
                && environments::is_environment(&folder)
                && environments::interpreter(&folder).is_some()
            {
                return Some(at.shown(name));
            }
        }
    }
    None
}

/// What the folder's dependency files list, lowercased, with the file
/// each part came from.
fn dependencies(dir: &Dir) -> Vec<(String, String)> {
    let mut files: Vec<String> = dir
        .files
        .iter()
        .filter(|f| f.starts_with("requirements") && f.ends_with(".txt"))
        .cloned()
        .collect();
    files.extend(
        ["pyproject.toml", "Pipfile", "setup.py", "setup.cfg"]
            .iter()
            .map(|f| f.to_string()),
    );
    let mut found = Vec::new();
    for file in files {
        if let Some(text) = dir.read(&file) {
            found.push((file, text.to_lowercase()));
        }
    }
    let entries = dir
        .has_dir("requirements")
        .then(|| std::fs::read_dir(dir.path.join("requirements")).ok())
        .flatten();
    for entry in entries.into_iter().flatten().flatten().take(20) {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.ends_with(".txt") {
            continue;
        }
        if let Some(text) = super::walk::read_small(&entry.path()) {
            found.push((format!("requirements/{name}"), text.to_lowercase()));
        }
    }
    found
}

/// The dependency file that lists `name`, if one does.
fn depends_on<'a>(deps: &'a [(String, String)], name: &str) -> Option<&'a str> {
    let pattern = Regex::new(&format!(
        r#"(?m)(^|[\s"'\[,(]){}([\s<>=~!\[;,"')]|$)"#,
        regex::escape(name)
    ))
    .ok()?;
    deps.iter()
        .find(|(_, text)| pattern.is_match(text))
        .map(|(file, _)| file.as_str())
}

/// Why pytest is the folder's test runner, if it is.
fn pytest(dir: &Dir, deps: &[(String, String)]) -> Option<String> {
    let mut signs: Vec<String> = ["pytest.ini", "conftest.py"]
        .iter()
        .filter(|f| dir.has(f))
        .map(|f| f.to_string())
        .collect();
    if dir
        .read("pyproject.toml")
        .is_some_and(|t| t.contains("[tool.pytest"))
    {
        signs.push("[tool.pytest] in pyproject.toml".into());
    }
    if dir
        .read("setup.cfg")
        .is_some_and(|t| t.contains("[tool:pytest]"))
        || dir.read("tox.ini").is_some_and(|t| t.contains("[pytest]"))
    {
        signs.push("pytest settings".into());
    }
    if signs.is_empty() {
        if let Some(file) = depends_on(deps, "pytest") {
            signs.push(format!("pytest in {file}"));
        }
    }
    (!signs.is_empty()).then(|| signs.join(", "))
}

/// The folders with Django migrations, one or two levels inside `dir`.
fn migration_apps(dir: &Dir) -> usize {
    let mut count = 0;
    for name in dir.dirs.iter().filter(|n| !n.starts_with('.')).take(200) {
        let child = dir.path.join(name);
        if child.join("migrations").is_dir() {
            count += 1;
            continue;
        }
        if let Ok(entries) = std::fs::read_dir(&child) {
            for entry in entries.flatten().take(200) {
                if entry.path().join("migrations").is_dir() {
                    count += 1;
                }
            }
        }
    }
    count
}

const ENV_FILES: [&str; 3] = [".env", ".env.local", ".env.development"];

pub(super) fn find(project: &Project, dir: &Dir, seen: &mut Seen) -> Option<Draft> {
    let marked = MARKERS.iter().any(|m| dir.has(m));
    let inside = seen.inside(&dir.rel);
    let sources: Vec<Source> = sources(dir)
        .into_iter()
        .filter(|s| !seen.files.contains(&join(&dir.rel, &s.file)))
        .collect();
    let fastapi = sources
        .iter()
        .find_map(|s| FASTAPI.captures(&s.text).map(|c| (s, c[1].to_owned())));
    let flask = sources.iter().find(|s| {
        FLASK.is_match(&s.text) || (s.text.contains("flask") && FACTORY.is_match(&s.text))
    });
    let django = dir.has("manage.py");
    if inside && !django && fastapi.is_none() && flask.is_none() {
        return None;
    }
    if !marked && !django && fastapi.is_none() && flask.is_none() {
        return None;
    }
    seen.roots.push(dir.rel.clone());
    for s in &sources {
        seen.files.insert(join(&dir.rel, &s.file));
    }
    let folder = dir.rel.as_str();
    let deps = dependencies(dir);
    let venv = venv(project, dir);

    let (id, name, icon, label) = if django {
        ("django", "Django", "django", "Backend")
    } else if fastapi.is_some() {
        ("fastapi", "FastAPI", "python", "API")
    } else if flask.is_some() {
        ("flask", "Flask", "python", "API")
    } else {
        ("python", "Python", "python", "Python")
    };
    let mut draft = Draft::new(Tier::Backend, id, label, name, icon, folder);
    let mut source = Vec::new();

    if django {
        source.push(dir.shown("manage.py"));
        let from_env = ENV_FILES.iter().find_map(|file| {
            project
                .env(dir, file)
                .into_iter()
                .find(|(k, _)| k == "DJANGO_SETTINGS_MODULE")
                .map(|(_, v)| (dir.shown(file), v))
        });
        let settings = from_env.or_else(|| {
            let text = dir.read("manage.py")?;
            let module = SETTINGS.captures(&text)?[1].to_owned();
            Some(("manage.py".to_owned(), module))
        });
        let port = project
            .env_var(dir, &ENV_FILES, "PORT")
            .and_then(|(_, v)| v.parse::<u16>().ok())
            .unwrap_or(8000);
        let mut why = "manage.py".to_owned();
        let mut s = suggest(
            "play",
            format!("$PYTHON manage.py runserver {port}"),
            folder,
            String::new(),
        );
        if let Some((from, module)) = settings {
            s.env = format!("DJANGO_SETTINGS_MODULE={module}");
            if from != "manage.py" {
                why.push_str(&format!(", settings module from {from}"));
            }
        }
        s.why = why;
        s.ready = Wait::Port(port);
        draft.add(Role::Server, s);
        let apps = migration_apps(dir);
        if apps > 0 {
            let why = if apps == 1 {
                "migrations/ in 1 app".to_owned()
            } else {
                format!("migrations/ in {apps} apps")
            };
            draft.add(
                Role::Migrate,
                suggest("rocket", "$PYTHON manage.py migrate", folder, why),
            );
        }
    } else if let Some((file, var)) = &fastapi {
        source.push(dir.shown(&file.file));
        let port = RUN_PORT
            .captures(&file.text)
            .and_then(|c| c[1].parse().ok())
            .unwrap_or(8000);
        let mut s = suggest(
            "play",
            match port {
                8000 => format!("$PYTHON -m uvicorn {}:{var} --reload", file.module),
                port => format!(
                    "$PYTHON -m uvicorn {}:{var} --reload --port {port}",
                    file.module
                ),
            },
            folder,
            format!("{var} = FastAPI() in {}", file.file),
        );
        s.ready = Wait::Port(port);
        draft.add(Role::Server, s);
    } else if let Some(file) = flask {
        source.push(dir.shown(&file.file));
        let mut why = if FLASK.is_match(&file.text) {
            format!("Flask(__name__) in {}", file.file)
        } else {
            format!("create_app() in {}", file.file)
        };
        let named = project
            .env_var(dir, &[".flaskenv", ".env"], "FLASK_APP")
            .map(|(_, v)| v);
        let module = named.clone().unwrap_or_else(|| file.module.clone());
        if named.is_some() {
            why.push_str(", FLASK_APP");
        }
        let mut s = suggest(
            "play",
            format!("$PYTHON -m flask --app {module} run --debug"),
            folder,
            String::new(),
        );
        let port = project
            .env_var(dir, &[".flaskenv", ".env"], "FLASK_RUN_PORT")
            .and_then(|(from, v)| Some((from, v.parse::<u16>().ok()?)));
        match port {
            Some((from, port)) => {
                if dir.has(".flaskenv") {
                    source.push(dir.shown(".flaskenv"));
                }
                s.env = format!("FLASK_RUN_PORT={port}");
                s.ready = Wait::Port(port);
                why.push_str(&format!(", port from {from}"));
            }
            None => s.ready = Wait::Port(5000),
        }
        s.why = why;
        draft.add(Role::Server, s);
    } else {
        source.extend(
            MARKERS
                .iter()
                .filter(|m| dir.has(m))
                .take(2)
                .map(|m| dir.shown(m)),
        );
    }

    if let Some(why) = pytest(dir, &deps) {
        draft.add(
            Role::Test,
            suggest("test-tube", "$PYTHON -m pytest", folder, why),
        );
    } else if django {
        draft.add(
            Role::Test,
            suggest("test-tube", "$PYTHON manage.py test", folder, "manage.py"),
        );
    }

    let celery = dir
        .dirs
        .iter()
        .find(|name| dir.path.join(name).join("celery.py").is_file())
        .map(|package| (package.clone(), format!("{package}/celery.py")))
        .or_else(|| {
            ["celery_app.py", "tasks.py", "worker.py", "celery.py"]
                .iter()
                .find(|f| dir.read(f).is_some_and(|t| CELERY.is_match(&t)))
                .map(|f| (f.trim_end_matches(".py").to_owned(), f.to_string()))
        });
    if let Some((module, file)) = celery {
        let mut s = suggest(
            "package",
            format!("$PYTHON -m celery -A {module} worker -l info"),
            folder,
            file,
        );
        s.sure = false;
        draft.add(Role::Worker, s);
    }

    if let Some(venv) = venv {
        source.push(venv);
    }
    draft.tech.source = source.join(" · ");
    Some(draft)
}
