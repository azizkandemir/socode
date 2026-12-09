//! The manager against the real gopls, vtsls and Vue language server. Each
//! test needs its tools and passes without doing anything when they are not
//! named: `SOCODE_TEST_GO_BIN` is a folder holding `gopls` (with `go` on
//! the path), `SOCODE_TEST_NODE_MODULES` a `node_modules` folder with
//! `@vtsls/language-server`, `@vue/language-server` and `typescript`.
use super::client::CancelToken;
use super::manager::{DocumentContext, Manager, ManagerOptions};
use super::position::LineIndex;
use super::types::{Diagnostic, ServerState, Severity};
use crate::code::toolchain::Toolchain;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const PATIENCE: Duration = Duration::from_secs(120);

struct Project {
    _folder: tempfile::TempDir,
    root: PathBuf,
    context: DocumentContext,
}

fn project(extra_path: Option<&Path>, files: &[(&str, &str)]) -> Project {
    let folder = tempfile::tempdir().unwrap();
    let root = folder.path().canonicalize().unwrap();
    for (name, text) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    let mut folders: Vec<PathBuf> = extra_path.map(Path::to_path_buf).into_iter().collect();
    folders.extend(std::env::split_paths(
        &std::env::var_os("PATH").unwrap_or_default(),
    ));
    let search_path = std::env::join_paths(folders)
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let context = DocumentContext {
        checkout: root.clone(),
        project: root.clone(),
        toolchain: Toolchain {
            venv: None,
            environment: vec![("PATH".into(), search_path.clone())],
            search_path,
        },
    };
    Project {
        _folder: folder,
        root,
        context,
    }
}

fn manager() -> Manager {
    Manager::new(ManagerOptions {
        request_timeout: Duration::from_secs(60),
        ..ManagerOptions::default()
    })
}

fn offset(text: &str, needle: &str) -> usize {
    text.find(needle)
        .unwrap_or_else(|| panic!("{needle:?} is not in the text"))
}

/// Waits for a diagnostic the servers may take a moment to send: the first
/// report of a server that is still loading a project can be empty.
fn diagnostic(manager: &Manager, path: &Path, wanted: impl Fn(&Diagnostic) -> bool) -> Diagnostic {
    let deadline = Instant::now() + PATIENCE;
    loop {
        let found = manager
            .diagnostics_settled(path, Duration::from_secs(5))
            .unwrap_or_default();
        if let Some(diagnostic) = found.iter().find(|diagnostic| wanted(diagnostic)) {
            return diagnostic.clone();
        }
        assert!(
            Instant::now() < deadline,
            "the diagnostic never came; got {found:#?}; servers {:#?}",
            manager.statuses()
        );
        std::thread::sleep(Duration::from_millis(300));
    }
}

const GO_MAIN: &str = r#"package main

import "fmt"

func main() {
	circle := Circle{Radius: 2}
	var text int = Describe(circle, "label")
	fmt.Println(text, circle.Area())
}
"#;

const GO_SHAPES: &str = r#"package main

import "fmt"

// Circle is a circle.
type Circle struct {
	Radius float64
}

// Area is the area of the circle.
func (c Circle) Area() float64 {
	return 3.14159 * c.Radius * c.Radius
}

// Describe says what a shape is.
func Describe(shape Circle, label string) string {
	return fmt.Sprintf("%s: %f", label, shape.Area())
}
"#;

#[test]
fn real_gopls_answers_for_a_small_module() {
    let Some(bin) = std::env::var_os("SOCODE_TEST_GO_BIN").map(PathBuf::from) else {
        return;
    };
    let project = project(
        Some(&bin),
        &[
            ("go.mod", "module example.com/sample\n\ngo 1.21\n"),
            ("main.go", GO_MAIN),
            ("shapes.go", GO_SHAPES),
        ],
    );
    let manager = manager();
    let main = project.root.join("main.go");
    let shapes = project.root.join("shapes.go");
    let none = CancelToken::new();
    manager.open(&main, GO_MAIN, &project.context);

    let error = diagnostic(&manager, &main, |found| {
        found.server == "gopls" && found.range.start.line == 6
    });
    assert_eq!(error.severity, Severity::Error);
    assert!(error.message.contains("string"), "{error:?}");
    let index = LineIndex::new(GO_MAIN);
    let start = index.offset_of(GO_MAIN, error.range.start);
    assert!(GO_MAIN[start..].starts_with("Describe(circle"), "{error:?}");

    let statuses = manager.statuses();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].server, "gopls");
    assert_eq!(statuses[0].root, project.root);
    assert!(
        matches!(
            statuses[0].state,
            ServerState::Ready | ServerState::Indexing { .. }
        ),
        "{statuses:?}"
    );

    // Navigation into the module's other file, and back to every use.
    let at = offset(GO_MAIN, "Describe(circle");
    let found = manager.definition(&main, at, &none).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].path, shapes);
    assert_eq!(found[0].range.start.line, 15);
    let uses = manager.references(&main, at, true, &none).unwrap();
    assert!(uses.iter().any(|place| place.path == main), "{uses:?}");
    assert!(uses.iter().any(|place| place.path == shapes), "{uses:?}");

    let hover = manager.hover(&main, at, &none).unwrap().unwrap();
    assert!(hover.contents.contains("func Describe"), "{hover:?}");
    assert!(hover.contents.contains("says what a shape is"), "{hover:?}");

    // Members of a value, after the dot.
    let dot = offset(GO_MAIN, "circle.Area") + "circle.".len();
    let list = manager.completion(&main, dot, Some('.'), &none).unwrap();
    let labels: Vec<&str> = list.items.iter().map(|item| item.label.as_str()).collect();
    assert!(labels.contains(&"Area"), "{labels:?}");
    assert!(labels.contains(&"Radius"), "{labels:?}");

    // An edit that fixes the error clears it.
    let fixed = GO_MAIN.replace("var text int", "var text string");
    manager.change(&main, &fixed);
    let deadline = Instant::now() + PATIENCE;
    loop {
        let left = manager
            .diagnostics_settled(&main, Duration::from_secs(5))
            .unwrap_or_default();
        if !left.iter().any(|found| found.severity == Severity::Error) {
            break;
        }
        assert!(Instant::now() < deadline, "the error stayed: {left:#?}");
        std::thread::sleep(Duration::from_millis(300));
    }
    manager.saved(&main);
    manager.close(&main);
    manager.stop_all();
}

/// A project whose `node_modules` is the test's, the way a package has it.
fn node_project(files: &[(&str, &str)]) -> Option<Project> {
    let modules = PathBuf::from(std::env::var_os("SOCODE_TEST_NODE_MODULES")?);
    let project = project(None, files);
    #[cfg(unix)]
    std::os::unix::fs::symlink(&modules, project.root.join("node_modules")).ok()?;
    #[cfg(not(unix))]
    let _ = modules;
    Some(project)
}

const TSCONFIG: &str = r#"{
  "compilerOptions": {
    "target": "es2022",
    "module": "esnext",
    "moduleResolution": "bundler",
    "strict": true,
    "jsx": "preserve",
    "skipLibCheck": true
  },
  "include": ["src"]
}
"#;

const TS_SHAPES: &str = r#"export class Circle {
  constructor(public radius: number) {}

  /** The area of the circle. */
  area(): number {
    return 3.14159 * this.radius ** 2;
  }
}

/** Says what a shape is. */
export function describe(shape: Circle, label: string): string {
  return `${label}: ${shape.area()}`;
}
"#;

const TS_MAIN: &str = r#"import { Circle, describe } from "./shapes";

const circle = new Circle(2);
const text: number = describe(circle, "label");
console.log(text, circle.area());
"#;

#[test]
fn real_typescript_server_answers_for_a_small_package() {
    let Some(project) = node_project(&[
        (
            "package.json",
            "{ \"name\": \"sample\", \"private\": true }\n",
        ),
        ("tsconfig.json", TSCONFIG),
        ("src/shapes.ts", TS_SHAPES),
        ("src/main.ts", TS_MAIN),
    ]) else {
        return;
    };
    let manager = manager();
    let main = project.root.join("src/main.ts");
    let shapes = project.root.join("src/shapes.ts");
    let none = CancelToken::new();
    manager.open(&main, TS_MAIN, &project.context);

    let error = diagnostic(&manager, &main, |found| {
        found.server == "typescript" && found.range.start.line == 3
    });
    assert_eq!(error.severity, Severity::Error);
    assert_eq!(error.code.as_deref(), Some("2322"), "{error:?}");

    // Found in the package's own node_modules, not on the path.
    let statuses = manager.statuses();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].name, "vtsls");
    assert!(
        statuses[0].command.contains("node_modules/.bin/vtsls"),
        "{statuses:?}"
    );
    assert_eq!(statuses[0].root, project.root);

    let at = offset(TS_MAIN, "describe(circle");
    let found = manager.definition(&main, at, &none).unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].path, shapes);
    assert_eq!(found[0].range.start.line, 10);
    let uses = manager.references(&main, at, true, &none).unwrap();
    assert!(uses.iter().any(|place| place.path == shapes), "{uses:?}");

    let hover = manager.hover(&main, at, &none).unwrap().unwrap();
    assert!(
        hover.contents.contains("describe(shape: Circle"),
        "{hover:?}"
    );
    assert!(hover.contents.contains("Says what a shape is"), "{hover:?}");

    let dot = offset(TS_MAIN, "circle.area") + "circle.".len();
    let list = manager.completion(&main, dot, Some('.'), &none).unwrap();
    let labels: Vec<&str> = list.items.iter().map(|item| item.label.as_str()).collect();
    assert!(labels.contains(&"area"), "{labels:?}");
    assert!(labels.contains(&"radius"), "{labels:?}");

    let help = manager
        .signature_help(&main, offset(TS_MAIN, "circle, \"label\""), &none)
        .unwrap()
        .unwrap();
    assert!(
        help.signatures[0].label.contains("shape: Circle"),
        "{help:?}"
    );
    manager.close(&main);
    manager.stop_all();
}

const VUE_HELLO: &str = r#"<script setup lang="ts">
defineProps<{ title: string; count?: number }>();
</script>

<template>
  <h1 class="title">{{ title }}</h1>
</template>

<style scoped>
.title {
  color: teal;
}
</style>
"#;

const VUE_APP: &str = r#"<script setup lang="ts">
import { ref } from "vue";
import HelloWorld from "./HelloWorld.vue";

const count = ref(0);
const label: number = "wrong";
function increment() {
  count.value += 1;
}
</script>

<template>
  <HelloWorld title="Sample" />
  <button @click="increment">{{ count }} {{ label }}</button>
  <
</template>
"#;

#[test]
fn real_vue_and_typescript_servers_share_a_component() {
    let Some(project) = node_project(&[
        ("package.json", "{ \"name\": \"sample\", \"private\": true }\n"),
        ("tsconfig.json", TSCONFIG),
        (
            "src/env.d.ts",
            "declare module \"*.vue\" {\n  import type { DefineComponent } from \"vue\";\n  const component: DefineComponent;\n  export default component;\n}\n",
        ),
        ("src/HelloWorld.vue", VUE_HELLO),
        ("src/App.vue", VUE_APP),
    ]) else {
        return;
    };
    // The sample needs `vue` itself for `ref`; without it the test still
    // checks everything that does not depend on its types.
    let manager = manager();
    let app = project.root.join("src/App.vue");
    let hello = project.root.join("src/HelloWorld.vue");
    let none = CancelToken::new();
    manager.open(&app, VUE_APP, &project.context);

    // The script's type error is TypeScript's, read through the Vue plugin.
    let error = diagnostic(&manager, &app, |found| {
        found.server == "typescript" && found.range.start.line == 5
    });
    assert_eq!(error.severity, Severity::Error);
    assert_eq!(error.code.as_deref(), Some("2322"), "{error:?}");

    let statuses = manager.statuses();
    let mut servers: Vec<&str> = statuses
        .iter()
        .map(|status| status.server.as_str())
        .collect();
    servers.sort_unstable();
    assert_eq!(servers, ["typescript", "vue"], "{statuses:#?}");

    // A name of the script, used in the template.
    let at = offset(VUE_APP, "increment\">");
    let found = manager.definition(&app, at, &none).unwrap();
    assert!(
        found
            .iter()
            .any(|place| place.path == app && place.range.start.line == 6),
        "{found:?}"
    );
    let hover = manager
        .hover(&app, offset(VUE_APP, "count = ref"), &none)
        .unwrap()
        .unwrap();
    assert!(hover.contents.contains("count"), "{hover:?}");

    // The component's tag leads to its file.
    let tag = offset(VUE_APP, "HelloWorld title") + 2;
    let found = manager.definition(&app, tag, &none).unwrap();
    assert!(found.iter().any(|place| place.path == hello), "{found:?}");

    // Tags in the template are the Vue server's: HTML's own, and the
    // components the script imports, which it learns from TypeScript.
    let open = offset(VUE_APP, "  <\n") + 3;
    let deadline = Instant::now() + PATIENCE;
    loop {
        let list = manager.completion(&app, open, Some('<'), &none).unwrap();
        let labels: Vec<&str> = list.items.iter().map(|item| item.label.as_str()).collect();
        if labels.contains(&"div") && labels.contains(&"HelloWorld") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "no tags among {labels:?}; {:#?}",
            manager.statuses()
        );
        std::thread::sleep(Duration::from_millis(500));
    }
    manager.close(&app);
    manager.stop_all();
}
