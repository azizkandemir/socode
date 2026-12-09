//! The "Language tools" settings page on a real shell: what it finds for a
//! checkout, and, with `SOCODE_TEST_INSTALL` set (it downloads from the
//! package index), a virtual environment made and a tool installed into it
//! through terminal tabs of the dock.
use super::Fixture;
use crate::{
    code_insight::tools_page::{self, PAGE},
    code_shell::{languages, settings},
    notifications::tools_notice,
};
use gpui::TestAppContext;
use socode_core::{
    code::tools::{self, Base, Group},
    terminal_setup::TerminalSetup,
};
use std::time::Duration;

/// An install takes as long as its download.
pub(super) fn wait(fx: &mut Fixture, what: &str, mut done: impl FnMut(&mut Fixture) -> bool) {
    for _ in 0..18_000 {
        fx.visual.run_until_parked();
        if done(fx) {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out waiting for {what}");
}

#[gpui::test]
fn the_tools_page_lists_what_a_checkout_has_and_installs_what_it_lacks(cx: &mut TestAppContext) {
    // No stand-in interpreter: the checkout starts without an environment.
    let mut fx = Fixture::with(
        &[("app.py", "print('hello')\n")],
        Some(TerminalSetup::default()),
        cx,
    );
    fx.visual.update(|_, cx| tools_page::register(cx));
    let project = fx.project.clone();
    assert!(fx.feature(move |window, cx| settings::open(&project, PAGE, window, cx)));
    fx.visual.run_until_parked();
    assert!(fx.visual.debug_bounds("code-tools-settings").is_some());
    let page = fx
        .visual
        .update(|_, cx| tools_page::last_page(cx))
        .expect("the page was built");
    wait(&mut fx, "the first look", |fx| {
        page.read_with(&fx.visual, |page, _| page.groups().is_some())
    });
    let (groups, python) = page.read_with(&fx.visual, |page, _| {
        let groups = page.groups().unwrap();
        let titles: Vec<Group> = groups.iter().map(|group| group.group).collect();
        (titles, groups[0].clone())
    });
    // Every group is looked at; the page shows those of the project's languages.
    assert_eq!(groups, Group::ALL);
    assert!(!matches!(python.base, Base::Ready(_)), "{:?}", python.base);
    let listed: Vec<&str> = python.tools.iter().map(|state| state.tool.id).collect();
    assert_eq!(listed, ["basedpyright", "ruff", "debugpy", "pytest"]);
    fx.visual.run_until_parked();
    assert!(fx.visual.debug_bounds("code-tools-row-ruff").is_some());
    assert!(fx.visual.debug_bounds("code-tools-row-gopls").is_none());
    assert!(fx.visual.debug_bounds("code-tools-row-js-debug").is_none());

    // A language the files do not show is the project's once it says so,
    // and a choice that says what the files say is not kept.
    let choose = |fx: &mut Fixture, group: Group, on: bool| {
        let page = page.clone();
        fx.feature(move |window, cx| {
            page.update(cx, |page, cx| page.choose(group, on, window, cx))
        });
        fx.visual.run_until_parked();
        let project = fx.project.clone();
        fx.visual
            .update(move |_, cx| settings::value(&project, languages::KEY, cx))
    };
    assert_eq!(
        choose(&mut fx, Group::Go, true),
        Some(serde_json::json!({ "go": true }))
    );
    assert!(fx.visual.debug_bounds("code-tools-row-gopls").is_some());
    assert_eq!(
        choose(&mut fx, Group::Python, false),
        Some(serde_json::json!({ "go": true, "python": false }))
    );
    assert!(fx.visual.debug_bounds("code-tools-row-ruff").is_none());
    assert_eq!(
        choose(&mut fx, Group::Go, false),
        Some(serde_json::json!({ "python": false }))
    );
    assert_eq!(choose(&mut fx, Group::Python, true), None);
    assert!(fx.visual.debug_bounds("code-tools-row-ruff").is_some());
    assert!(fx.visual.debug_bounds("code-tools-row-gopls").is_none());

    // Nothing goes into a Python that is not the checkout's.
    let ruff = tools::tool("ruff").unwrap();
    if python.tools[1].found.is_none() {
        page.update(&mut fx.visual, |page, cx| page.install(vec![ruff], cx));
        wait(&mut fx, "the refusal", |fx| {
            page.read_with(&fx.visual, |page, _| !page.busy())
        });
        let problem = page.read_with(&fx.visual, |page, _| page.problem().map(str::to_owned));
        let problem = problem.unwrap_or_default();
        assert!(
            problem.contains("no virtual environment") || problem.contains("No Python"),
            "{problem}"
        );
    }

    if std::env::var_os("SOCODE_TEST_INSTALL").is_none() {
        return;
    }
    page.update(&mut fx.visual, |page, cx| page.create_environment(cx));
    wait(&mut fx, "the environment", |fx| {
        page.read_with(&fx.visual, |page, _| !page.busy())
    });
    let problem = page.read_with(&fx.visual, |page, _| page.problem().map(str::to_owned));
    assert_eq!(problem, None);
    assert!(fx.root.join(".venv/bin/python").exists());
    wait(&mut fx, "the look after it", |fx| {
        page.read_with(&fx.visual, |page, _| {
            matches!(page.groups().unwrap()[0].base, Base::Ready(_))
        })
    });

    page.update(&mut fx.visual, |page, cx| page.install(vec![ruff], cx));
    assert!(page.read_with(&fx.visual, |page, _| page.busy()));
    wait(&mut fx, "the install", |fx| {
        page.read_with(&fx.visual, |page, _| !page.busy())
    });
    let problem = page.read_with(&fx.visual, |page, _| page.problem().map(str::to_owned));
    assert_eq!(problem, None);
    let installed = fx.root.join(".venv/bin/ruff");
    wait(&mut fx, "ruff to be found", |fx| {
        page.read_with(&fx.visual, |page, _| {
            page.groups().unwrap()[0].tools[1].found.as_ref() == Some(&installed)
        })
    });
}

#[gpui::test]
fn missing_tools_are_announced_once_and_not_after_dont_show_again(cx: &mut TestAppContext) {
    let mut fx = Fixture::with(
        &[("app.py", "print('hello')\n")],
        Some(TerminalSetup::default()),
        cx,
    );
    // The project is open already: registering looks at it.
    fx.visual.update(|_, cx| tools_page::register(cx));
    let project = fx.project.clone();
    let settle = |fx: &mut Fixture, what: &str| {
        wait(fx, what, |fx| {
            fx.visual.update(|_, cx| !tools_page::looking(cx))
        });
        fx.visual.run_until_parked();
    };
    settle(&mut fx, "the look at the open project");
    let notice = fx.visual.update(|_, cx| tools_notice::entity(cx));
    let shown = notice.read_with(&fx.visual, |notice, _| notice.shown().cloned());
    let shown = shown.expect("the missing tools are announced");
    assert_eq!(shown.project, project);
    // Python only: nothing in the folder is Go or Node.
    assert_eq!(shown.lines.len(), 1, "{:?}", shown.lines);
    assert!(shown.lines[0].starts_with("Python: "), "{:?}", shown.lines);
    // Which of them are missing depends on the machine's PATH (ruff and
    // basedpyright are often installed for the user).
    assert!(
        ["basedpyright", "ruff", "debugpy"]
            .iter()
            .any(|tool| shown.lines[0].contains(tool)),
        "{:?}",
        shown.lines
    );
    assert!(!shown.lines[0].contains("pytest"), "{:?}", shown.lines);
    assert!(fx.visual.debug_bounds("tools-notice").is_some());

    // "Show" opens the page and puts the card away.
    notice.update(&mut fx.visual, |notice, cx| notice.answer(false, cx));
    fx.visual.run_until_parked();
    assert!(fx.visual.debug_bounds("code-tools-settings").is_some());
    assert!(fx.visual.debug_bounds("tools-notice").is_none());

    // The next time the project opens it is told again...
    let again = project.clone();
    fx.visual
        .update(move |_, cx| tools_page::open_again(&again, cx));
    settle(&mut fx, "the second look");
    assert!(notice.read_with(&fx.visual, |notice, _| notice.is_visible()));

    // ...until "Don't show again", which the project remembers.
    notice.update(&mut fx.visual, |notice, cx| notice.answer(true, cx));
    fx.visual.run_until_parked();
    assert!(!notice.read_with(&fx.visual, |notice, _| notice.is_visible()));
    let saved = project.clone();
    let value = fx
        .visual
        .update(move |_, cx| settings::value(&saved, PAGE, cx));
    assert_eq!(value, Some(serde_json::json!({ "quiet": true })));
    let again = project.clone();
    fx.visual
        .update(move |_, cx| tools_page::open_again(&again, cx));
    settle(&mut fx, "the look that stays quiet");
    assert!(!notice.read_with(&fx.visual, |notice, _| notice.is_visible()));
}
