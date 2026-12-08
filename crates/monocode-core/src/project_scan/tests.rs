use super::*;
use crate::db::source::DbKind;
use std::collections::HashSet;
use std::path::Path;

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A virtualenv's interpreter, as far as the scan looks.
fn venv(root: &Path, folder: &str) {
    write(root, &format!("{folder}/bin/python"), "");
    write(root, &format!("{folder}/pyvenv.cfg"), "");
}

fn tech<'a>(scan: &'a Scan, id: &str) -> &'a Technology {
    scan.technologies
        .iter()
        .find(|t| t.id == id)
        .unwrap_or_else(|| panic!("no {id} in {:#?}", scan.technologies))
}

fn named<'a>(tech: &'a Technology, name: &str) -> &'a Suggestion {
    tech.suggestions
        .iter()
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no {name} in {:#?}", tech.suggestions))
}

/// The scan without the user's shell files or running proxies.
fn scan_of(root: &Path) -> Scan {
    scan_project(root, &[])
}

const VUE_PACKAGE: &str = r#"{
  "name": "web",
  "scripts": {
    "dev": "vite",
    "build": "vue-tsc && vite build",
    "test:unit": "vitest",
    "lint": "eslint . --fix"
  },
  "dependencies": { "vue": "^3.4.0" },
  "devDependencies": { "vite": "^5.0.0", "vitest": "^1.0.0" }
}"#;

#[test]
fn a_bun_vite_vue_frontend() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "frontend/package.json", VUE_PACKAGE);
    write(root, "frontend/bun.lockb", "");
    let scan = scan_of(root);
    let vue = tech(&scan, "vue");
    assert_eq!(vue.name, "Vue");
    assert_eq!(vue.icon, "vue");
    assert_eq!(vue.folder, "frontend");
    assert_eq!(vue.source, "frontend/package.json · bun.lockb");
    let server = named(vue, "Frontend");
    assert_eq!(server.command, "bun run dev");
    assert_eq!(server.icon, "globe");
    assert_eq!(server.folder, "frontend");
    assert_eq!(server.ready, Wait::Port(5173));
    assert_eq!(server.why, "scripts.dev runs vite");
    assert_eq!(named(vue, "Build frontend").command, "bun run build");
    let tests = named(vue, "Frontend tests");
    assert_eq!(tests.command, "bun run test:unit");
    assert_eq!(tests.why, "scripts[\"test:unit\"] runs vitest");
    assert_eq!(named(vue, "Lint frontend").why, "scripts.lint runs eslint");
}

#[test]
fn package_managers_and_ports_come_from_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "site/package.json",
        r#"{"scripts": {"dev": "next dev --port 3100"}, "dependencies": {"next": "14", "react": "18"}}"#,
    );
    write(root, "pnpm-lock.yaml", "");
    write(
        root,
        "admin/package.json",
        r#"{"scripts": {"start": "ng serve"}, "dependencies": {"@angular/core": "17"}}"#,
    );
    write(root, "admin/yarn.lock", "");
    let scan = scan_of(root);
    let next = tech(&scan, "next");
    assert_eq!(next.name, "Next.js");
    assert_eq!(next.source, "site/package.json · pnpm-lock.yaml");
    let angular = tech(&scan, "angular");
    // Two frontends: each is called after its folder.
    let site = named(next, "Site frontend");
    assert_eq!(site.command, "pnpm dev");
    assert_eq!(site.ready, Wait::Port(3100));
    let admin = named(angular, "Admin frontend");
    assert_eq!(admin.command, "yarn start");
    assert_eq!(admin.ready, Wait::Port(4200));
}

#[test]
fn a_django_backend_with_its_virtualenv() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "backend/manage.py",
        "import os\nos.environ.setdefault('DJANGO_SETTINGS_MODULE', 'app.settings')\n",
    );
    write(
        root,
        "backend/.env",
        "DJANGO_SETTINGS_MODULE=app.settings.dev\n",
    );
    write(root, "backend/orders/migrations/__init__.py", "");
    write(root, "backend/users/migrations/__init__.py", "");
    write(root, "backend/pytest.ini", "[pytest]\n");
    write(root, "backend/conftest.py", "");
    write(root, "backend/app/__init__.py", "");
    write(
        root,
        "backend/app/celery.py",
        "from celery import Celery\napp = Celery('app')\n",
    );
    venv(root, "backend/.venv");
    let scan = scan_of(root);
    let django = tech(&scan, "django");
    assert_eq!(django.icon, "django");
    assert_eq!(django.source, "backend/manage.py · backend/.venv");
    let server = named(django, "Backend");
    assert_eq!(server.command, "$PYTHON manage.py runserver 8000");
    assert_eq!(server.env, "DJANGO_SETTINGS_MODULE=app.settings.dev");
    assert_eq!(server.ready, Wait::Port(8000));
    assert_eq!(server.why, "manage.py, settings module from backend/.env");
    let migrate = named(django, "Migrate");
    assert_eq!(migrate.command, "$PYTHON manage.py migrate");
    assert_eq!(migrate.icon, "rocket");
    assert_eq!(migrate.why, "migrations/ in 2 apps");
    let tests = named(django, "Backend tests");
    assert_eq!(tests.command, "$PYTHON -m pytest");
    assert_eq!(tests.why, "pytest.ini, conftest.py");
    let worker = named(django, "Worker");
    assert_eq!(worker.command, "$PYTHON -m celery -A app worker -l info");
    assert!(!worker.sure);
    // The folders inside the backend are not projects of their own.
    assert_eq!(scan.technologies.len(), 1);
}

#[test]
fn a_flask_app_with_its_port_in_flaskenv() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "api/app.py",
        "from flask import Flask\napp = Flask(__name__)\n",
    );
    write(root, "api/.flaskenv", "FLASK_RUN_PORT=5001\n");
    write(root, "api/requirements-dev.txt", "pytest==8.0\nblack\n");
    write(root, "api/requirements.txt", "flask>=3\n");
    let scan = scan_of(root);
    let flask = tech(&scan, "flask");
    assert_eq!(flask.name, "Flask");
    assert_eq!(flask.icon, "python");
    assert_eq!(flask.source, "api/app.py · api/.flaskenv");
    let server = named(flask, "API");
    assert_eq!(server.command, "$PYTHON -m flask --app app run --debug");
    assert_eq!(server.env, "FLASK_RUN_PORT=5001");
    assert_eq!(server.ready, Wait::Port(5001));
    assert_eq!(server.why, "Flask(__name__) in app.py, port from .flaskenv");
    let tests = named(flask, "API tests");
    assert_eq!(tests.why, "pytest in requirements-dev.txt");
}

#[test]
fn a_fastapi_app_in_a_package() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "pyproject.toml", "[project]\nname = 'svc'\n");
    write(root, "svc/__init__.py", "");
    write(
        root,
        "svc/main.py",
        "from fastapi import FastAPI\napi = FastAPI()\n",
    );
    let scan = scan_of(root);
    let fastapi = tech(&scan, "fastapi");
    let server = named(fastapi, "API");
    assert_eq!(server.command, "$PYTHON -m uvicorn svc.main:api --reload");
    assert_eq!(server.ready, Wait::Port(8000));
}

const COMPOSE: &str = r#"
services:
  postgres:
    image: postgres:16
    environment:
      POSTGRES_USER: app
      POSTGRES_PASSWORD: ${PG_PASSWORD:-secret}
      POSTGRES_DB: shop
    ports:
      - "5433:5432"
  redis:
    image: redis:7-alpine
    ports:
      - 6379:6379
  web:
    build: .
    ports:
      - "8000:8000"
"#;

#[test]
fn compose_starts_postgres_and_redis() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "docker-compose.yml", COMPOSE);
    let scan = scan_of(root);
    let compose = tech(&scan, "compose");
    assert_eq!(compose.icon, "docker");
    let up = named(compose, "Postgres and Redis");
    assert_eq!(up.command, "docker compose up postgres redis");
    assert_eq!(up.icon, "database");
    assert_eq!(up.ready, Wait::Port(5433));
    assert_eq!(up.why, "services postgres (5433) and redis (6379)");
    assert!(!named(compose, "Docker Compose").sure);

    let postgres = &scan.databases[0];
    assert_eq!(postgres.origin, "docker-compose.yml · service postgres");
    assert_eq!(postgres.source.kind, DbKind::Postgres);
    assert_eq!(postgres.source.port, 5433);
    assert_eq!(postgres.source.user, "app");
    assert_eq!(postgres.source.database, "shop");
    assert_eq!(postgres.source.name, "shop");
    assert_eq!(postgres.password.as_deref(), Some("secret"));
    assert!(postgres.missing.is_empty());
    assert!(postgres.source.save_password);
    assert_eq!(
        postgres.source.projects,
        vec![root.to_string_lossy().into_owned()]
    );
    let redis = &scan.databases[1];
    assert_eq!(redis.origin, "docker-compose.yml · service redis");
    assert_eq!(redis.source.kind, DbKind::Redis);
    assert_eq!(redis.source.name, "redis");
    assert!(redis.missing.is_empty());
    assert_eq!(scan.databases.len(), 2);
}

#[test]
fn env_urls_with_and_without_a_password() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "backend/.env",
        "DATABASE_URL=postgres://dev:p%40ss@localhost:5432/socradar_dev\n\
         ANALYTICS_DATABASE_URL=\"postgresql://reader@db.example.com/analytics\"\n\
         REDIS_URL=redis://localhost:6379/0\n",
    );
    write(
        root,
        "api/.env.local",
        "MONGO_URL=mongodb://admin@localhost:27017/analytics?authSource=admin\n",
    );
    write(
        root,
        "backend/.env.example",
        "DATABASE_URL=postgres://user:password@localhost:5432/example\n",
    );
    let scan = scan_of(root);
    let names: Vec<&str> = scan
        .databases
        .iter()
        .map(|d| d.source.name.as_str())
        .collect();
    assert_eq!(names, ["analytics", "socradar_dev", "analytics 2", "redis"]);

    let dev = &scan.databases[1];
    assert_eq!(dev.origin, "backend/.env · DATABASE_URL");
    assert_eq!(dev.source.user, "dev");
    assert_eq!(dev.password.as_deref(), Some("p@ss"));
    assert!(dev.missing.is_empty());

    let reader = &scan.databases[2];
    assert_eq!(reader.origin, "backend/.env · ANALYTICS_DATABASE_URL");
    assert_eq!(reader.source.host, "db.example.com");
    assert_eq!(reader.source.port, 5432);
    assert_eq!(reader.password, None);
    assert_eq!(reader.missing, vec![Missing::Password]);

    let mongo = &scan.databases[0];
    assert_eq!(mongo.origin, "api/.env.local · MONGO_URL");
    assert_eq!(mongo.source.kind, DbKind::MongoDb);
    assert_eq!(mongo.source.auth_source, "admin");
    assert_eq!(mongo.missing, vec![Missing::Password]);

    assert!(scan.databases[3].missing.is_empty());
}

#[test]
fn env_points_at_a_compose_service_and_saved_sources_are_left_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "docker-compose.yml", COMPOSE);
    write(
        root,
        ".env",
        "PGHOST=postgres\nPGUSER=app\nPGDATABASE=shop\n\
         CACHE_URL=redis://redis:6379/1\n",
    );
    let mut saved = DataSource::new_of(DbKind::Redis, "cache");
    saved.host = "127.0.0.1".into();
    let scan = scan_project(root, &[saved]);
    // The service's name is the port it is published on here, the same
    // server the compose file starts: found once, from `.env`.
    assert_eq!(scan.databases.len(), 1, "{:#?}", scan.databases);
    let postgres = &scan.databases[0];
    assert_eq!(postgres.origin, ".env · PG*");
    assert_eq!(postgres.source.host, "localhost");
    assert_eq!(postgres.source.port, 5433);
    assert_eq!(postgres.missing, vec![Missing::Password]);
}

#[test]
fn a_tunnel_from_the_shell_lacks_its_database_user_and_password() {
    let home = tempfile::tempdir().unwrap();
    write(
        home.path(),
        ".zshrc",
        "alias db-staging='cloud-sql-proxy proj:region:staging --port 6543'\n",
    );
    let mut found = Vec::new();
    databases::add_shell(&mut found, home.path(), &[]);
    let staging = found
        .iter()
        .find(|f| f.origin == "~/.zshrc")
        .expect("the alias is found");
    assert_eq!(staging.source.port, 6543);
    assert_eq!(
        staging.missing,
        vec![Missing::Database, Missing::User, Missing::Password]
    );
    assert!(staging.source.save_password);
}

#[test]
fn the_full_stack_starts_databases_then_backends_then_frontends() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "frontend/package.json", VUE_PACKAGE);
    write(root, "backend/manage.py", "");
    write(root, "docker-compose.yml", COMPOSE);
    write(
        root,
        "Makefile",
        "test:\n\tpytest\nlint:\n\truff .\nrelease:\n\t./release.sh\n",
    );
    let scan = scan_of(root);
    let order: Vec<&str> = scan.technologies.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(order, ["vue", "django", "compose", "make"]);
    assert_eq!(
        scan.groups,
        vec![SuggestedGroup {
            name: "Full stack".into(),
            members: vec![
                "Postgres and Redis".into(),
                "Backend".into(),
                "Frontend".into()
            ],
        }]
    );
    let make = tech(&scan, "make");
    assert_eq!(named(make, "Test all").command, "make test");
    assert_eq!(named(make, "Lint all").icon, "wand");
    assert!(!named(make, "make release").sure);
}

#[test]
fn one_server_makes_no_group() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "package.json", VUE_PACKAGE);
    assert!(scan_of(dir.path()).groups.is_empty());
}

#[test]
fn dependency_and_build_folders_are_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for skipped in [
        "node_modules/x",
        ".git/x",
        "target/x",
        "dist/x",
        "build/x",
        "vendor/x",
        ".next/x",
        "__pycache__/x",
    ] {
        write(root, &format!("{skipped}/package.json"), VUE_PACKAGE);
        write(root, &format!("{skipped}/manage.py"), "");
    }
    venv(root, "venv");
    write(root, "venv/lib/app/manage.py", "");
    write(root, "a/b/c/package.json", VUE_PACKAGE);
    let scan = scan_of(root);
    assert!(scan.technologies.is_empty(), "{:#?}", scan.technologies);
}

#[test]
fn suggestion_names_are_unique() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(root, "web/package.json", VUE_PACKAGE);
    write(root, "admin/package.json", VUE_PACKAGE);
    write(root, "Makefile", "test:\n\tx\n");
    write(root, "justfile", "test:\n    x\n");
    write(root, "svc/go.mod", "module example.com/svc\n");
    write(root, "svc/main.go", "package main\n");
    write(root, "tool/go.mod", "module example.com/tool\n");
    let scan = scan_of(root);
    let names: Vec<&str> = scan
        .technologies
        .iter()
        .flat_map(|t| t.suggestions.iter().map(|s| s.name.as_str()))
        .collect();
    let unique: HashSet<&&str> = names.iter().collect();
    assert_eq!(unique.len(), names.len(), "{names:?}");
    assert!(names.contains(&"Admin frontend"));
    assert!(names.contains(&"Web frontend tests"));
    assert!(names.contains(&"Test all (just)") || names.contains(&"Test all 2"));
    assert!(names.contains(&"Go tests (tool)"));
    let ids: Vec<&str> = scan.technologies.iter().map(|t| t.id.as_str()).collect();
    assert!(
        ids.contains(&"vue:web") && ids.contains(&"vue:admin"),
        "{ids:?}"
    );
}

#[test]
fn rust_workspaces_and_nextest() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write(
        root,
        "Cargo.toml",
        "[workspace]\nmembers = [\"crates/*\"]\n",
    );
    write(root, ".config/nextest.toml", "");
    write(root, "crates/app/Cargo.toml", "[package]\nname = \"app\"\n");
    write(root, "crates/app/src/main.rs", "fn main() {}");
    write(
        root,
        "crates/core/Cargo.toml",
        "[package]\nname = \"core\"\n[[bin]]\nname = \"helper\"\npath = \"src/helper.rs\"\n",
    );
    let scan = scan_of(root);
    assert_eq!(scan.technologies.len(), 1);
    let rust = tech(&scan, "rust");
    assert_eq!(rust.source, "Cargo.toml · 2 crates");
    assert_eq!(named(rust, "Run app").command, "cargo run -p app");
    let helper = named(rust, "Run helper");
    assert_eq!(helper.command, "cargo run -p core --bin helper");
    assert_eq!(named(rust, "Rust tests").command, "cargo nextest run");
}

#[test]
fn env_files_are_parsed_like_dotenv() {
    let vars = walk::parse_env(
        "# comment\nexport A=1\nB='x # y'\nC=\"${A}-2\"\nD=plain # note\nE=${MISSING:-dflt}\n",
    );
    let get = |k: &str| {
        vars.iter()
            .find(|(key, _)| key == k)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(get("A"), Some("1"));
    assert_eq!(get("B"), Some("x # y"));
    assert_eq!(get("C"), Some("1-2"));
    assert_eq!(get("D"), Some("plain"));
    assert_eq!(get("E"), Some("dflt"));
}

/// Prints the scan of `SOCODE_SCAN` (or the working folder):
/// `SOCODE_SCAN=~/Dev/app cargo test -p monocode-core print_scan -- --ignored --nocapture`.
#[test]
#[ignore]
fn print_scan() {
    let path = std::env::var("SOCODE_SCAN").unwrap_or_else(|_| ".".into());
    let home = std::env::var("HOME").unwrap_or_default();
    let started = std::time::Instant::now();
    let scan = scan(Path::new(&path), Path::new(&home), &[]);
    let took = started.elapsed();
    for t in &scan.technologies {
        println!(
            "{} [{}] icon={} folder={:?} source={:?}",
            t.name, t.id, t.icon, t.folder, t.source
        );
        for s in &t.suggestions {
            let ready = match s.ready {
                Wait::Port(port) => format!(" :{port}"),
                _ => String::new(),
            };
            let env = if s.env.is_empty() {
                String::new()
            } else {
                format!(" env {}", s.env)
            };
            println!(
                "  {}{} {:?} -> `{}` in {:?}{ready}{env} ({})",
                if s.sure { "" } else { "? " },
                s.name,
                s.icon,
                s.command,
                s.folder,
                s.why
            );
        }
    }
    for g in &scan.groups {
        println!("group {}: {}", g.name, g.members.join(" -> "));
    }
    for d in &scan.databases {
        let s = &d.source;
        println!(
            "db {} {} {}:{} db={:?} user={:?} password={} missing={:?} ({})",
            s.name,
            s.kind.label(),
            s.host,
            s.port,
            s.database,
            s.user,
            if d.password.is_some() {
                "found"
            } else {
                "none"
            },
            d.missing.iter().map(|m| m.label()).collect::<Vec<_>>(),
            d.origin
        );
    }
    let started = std::time::Instant::now();
    scan_project(Path::new(&path), &[]);
    println!(
        "took {took:?}, {:?} without the shell set-up",
        started.elapsed()
    );
}
