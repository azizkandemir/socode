//! The "Python environments" dialog on a real shell: which projects list
//! it, what it finds in a checkout, and an environment put in use, made,
//! filled and deleted. A stand-in `uv` on the project's PATH makes the
//! environment, so the whole path runs through terminal tabs of the dock
//! without a download.
use super::{Fixture, tools::wait};
use crate::{
    code_insight::environments_page::{self, PAGE},
    code_shell::{context, settings},
};
use gpui::TestAppContext;
use socode_core::terminal_setup::{TerminalSetup, Venv};
use std::path::{Path, PathBuf};

/// Says what it was asked, and makes what `uv venv` would.
const UV: &str = "#!/bin/sh\n\
    echo \"$*\" >> \"$(dirname \"$0\")/asked\"\n\
    if [ \"$1\" = venv ]; then\n\
    for last; do :; done\n\
    mkdir -p \"$last/bin\"\n\
    : > \"$last/bin/python\"\n\
    printf 'version_info = 3.99.0\\nuv = 0.0.0\\n' > \"$last/pyvenv.cfg\"\n\
    fi\n";

fn settled(fx: &mut Fixture, page: &gpui::Entity<environments_page::Page>, what: &str) {
    let page = page.clone();
    wait(fx, what, move |fx| {
        page.read_with(&fx.visual, |page, _| {
            !page.busy() && page.environments().is_some()
        })
    });
    fx.visual.run_until_parked();
}

#[gpui::test]
fn python_environments_are_listed_used_made_and_deleted(cx: &mut TestAppContext) {
    let tools = tempfile::tempdir().unwrap();
    let uv = tools.path().join("uv");
    std::fs::write(&uv, UV).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let setup = TerminalSetup {
        environment: format!("PATH={}:/usr/bin:/bin", tools.path().display()),
        ..TerminalSetup::default()
    };
    let mut fx = Fixture::with(
        &[
            ("app.py", "print('hello')\n"),
            ("requirements.txt", "flask\n"),
            (
                ".venv/pyvenv.cfg",
                "home = /opt/python/bin\nversion = 3.12.4\n",
            ),
            (".venv/bin/python", ""),
            ("envs/old/pyvenv.cfg", "version_info = 3.9.1.final.0\n"),
            ("envs/old/bin/python", ""),
        ],
        Some(setup),
        cx,
    );
    fx.visual.update(|_, cx| environments_page::register(cx));
    let (project, root) = (fx.project.clone(), fx.root.clone());

    // A project written in Python lists the page; another does not.
    let rust = tempfile::tempdir().unwrap();
    std::fs::write(rust.path().join("Cargo.toml"), "[package]\n").unwrap();
    let listed = |fx: &mut Fixture, project: &Path| {
        let project = project.to_string_lossy().into_owned();
        fx.visual.update(move |_, cx| {
            (settings::pages_for(&project, cx).iter()).any(|page| page.id == PAGE)
        })
    };
    assert!(listed(&mut fx, &root));
    assert!(!listed(&mut fx, rust.path()));

    let open = project.clone();
    assert!(fx.feature(move |window, cx| settings::open(&open, PAGE, window, cx)));
    fx.visual.run_until_parked();
    assert!(fx.visual.debug_bounds("python-environments").is_some());
    let page = fx
        .visual
        .update(|_, cx| environments_page::last_page(cx))
        .expect("the page was built");
    settled(&mut fx, &page, "the first look");
    let state = |fx: &mut Fixture| -> (Vec<PathBuf>, Option<PathBuf>, Venv) {
        let project = fx.project.clone();
        let venv = fx
            .visual
            .update(move |_, cx| context::terminal_setup(&project, cx).venv);
        page.read_with(&fx.visual, |page, _| {
            (page.environments().unwrap(), page.in_use(), venv)
        })
    };
    // The one the code features find by themselves is in use, though the
    // terminals were never told to activate one.
    assert_eq!(
        state(&mut fx),
        (
            vec![root.join(".venv"), root.join("envs/old")],
            Some(root.join(".venv")),
            Venv::Off
        )
    );
    assert!(fx.visual.debug_bounds("py-env-row-.venv").is_some());
    assert!(fx.visual.debug_bounds("py-env-row-envs/old").is_some());

    // "Use" is the terminal setup's virtual environment.
    let (used, target) = (page.clone(), root.join("envs/old"));
    fx.feature(move |window, cx| {
        used.update(cx, |page, cx| page.use_environment(&target, window, cx))
    });
    settled(&mut fx, &page, "the look after Use");
    let (_, in_use, venv) = state(&mut fx);
    assert_eq!(in_use, Some(root.join("envs/old")));
    assert_eq!(venv, Venv::Path("envs/old".into()));

    // A name that is taken is refused before anything runs.
    page.update(&mut fx.visual, |page, cx| {
        page.type_new("envs/old", "", cx);
        page.create(cx);
    });
    let problem = page.read_with(&fx.visual, |page, _| page.problem().map(str::to_owned));
    assert!(problem.unwrap_or_default().contains("is there already"));

    // A new one is made by uv with the Python asked for, then filled.
    page.update(&mut fx.visual, |page, cx| {
        page.type_new("envs/new", "3.99", cx);
        page.choose_sources(&["requirements.txt"]);
        page.create(cx);
    });
    assert!(page.read_with(&fx.visual, |page, _| page.busy()));
    settled(&mut fx, &page, "the new environment");
    let problem = page.read_with(&fx.visual, |page, _| page.problem().map(str::to_owned));
    assert_eq!(problem, None);
    let (found, in_use, _) = state(&mut fx);
    assert_eq!(
        found,
        [
            root.join(".venv"),
            root.join("envs/new"),
            root.join("envs/old")
        ]
    );
    // One was in use already, so the new one did not take its place.
    assert_eq!(in_use, Some(root.join("envs/old")));
    let asked = std::fs::read_to_string(tools.path().join("asked")).unwrap();
    let asked: Vec<&str> = asked.lines().collect();
    let python = root.join("envs/new/bin/python");
    assert_eq!(
        asked,
        [
            "venv --seed --python 3.99 envs/new".to_owned(),
            format!(
                "pip install --python {} -r requirements.txt",
                python.display()
            ),
        ]
    );

    // Deleting the one the setup names leaves the setup finding `.venv`.
    let target = root.join("envs/old");
    page.update(&mut fx.visual, |page, cx| page.delete(&target, cx));
    settled(&mut fx, &page, "the delete");
    assert!(!root.join("envs/old").exists());
    let (found, in_use, venv) = state(&mut fx);
    assert_eq!(found, [root.join(".venv"), root.join("envs/new")]);
    assert_eq!(in_use, Some(root.join(".venv")));
    assert_eq!(venv, Venv::Auto);
}
