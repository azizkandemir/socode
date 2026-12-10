//! Opening the Clone Repository dialog and opening what it cloned as a project.
use super::*;
use crate::clone_dialog::{CloneDialog, CloneEvent};
use std::path::{Path, PathBuf};

pub(super) struct OpenClone {
    pub view: Entity<CloneDialog>,
    _events: Subscription,
}

/// Where a clone goes unless the user chooses: beside the project in front,
/// else the home folder.
fn default_parent(project: &str) -> PathBuf {
    Path::new(project)
        .parent()
        .filter(|parent| parent.is_dir())
        .map(Path::to_path_buf)
        .or_else(socode_core::accounts::home)
        .unwrap_or_default()
}

impl Shell {
    pub(crate) fn open_clone_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(cx);
        // The open dialog may be cloning: it stays.
        if self.clone_dialog.is_some() {
            return;
        }
        let parent = default_parent(&self.workspace.project);
        let view = cx.new(|cx| CloneDialog::new(parent, cx));
        let events = cx.subscribe_in(&view, window, |this, _, event: &CloneEvent, window, cx| {
            this.clone_dialog = None;
            match event {
                // The same two steps as Open Project.
                CloneEvent::Cloned(path) => {
                    let path = path.to_string_lossy().into_owned();
                    this.workspace.add_project(&path);
                    this.select_project(path, window, cx);
                }
                CloneEvent::Close => this.focus_workspace(window, cx),
            }
            cx.notify();
        });
        window.focus(&view.read(cx).initial_focus(cx), cx);
        self.clone_dialog = Some(OpenClone {
            view,
            _events: events,
        });
        cx.notify();
    }

    pub(super) fn clone_modal(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let open = self.clone_dialog.as_ref()?;
        if let Some(focus) = open.view.read(cx).lost_focus(window, cx) {
            window.focus(&focus, cx);
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .child(open.view.clone())
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::worktree_dialog::tests::{bind, repo};
    use super::*;
    use crate::input::Input;
    use crate::shell::tests::window;
    use gpui::{TestAppContext, VisualTestContext, WindowHandle};

    /// The test shell with the Clone dialog open beside the repository `main`.
    fn open(cx: &mut TestAppContext, main: &str) -> (WindowHandle<Shell>, Entity<CloneDialog>) {
        bind(cx);
        let (window, _, _) = window(cx);
        let view = window
            .update(cx, |shell, w, cx| {
                shell.workspace.add_project(main);
                shell.select_project(main.to_owned(), w, cx);
                shell.open_clone_dialog(w, cx);
                shell.clone_dialog.as_ref().unwrap().view.clone()
            })
            .unwrap();
        cx.run_until_parked();
        (window, view)
    }

    fn set(input: &Entity<Input>, text: &str, cx: &mut VisualTestContext) {
        input.update(cx, |input, cx| input.set_text(text.to_owned(), cx));
        cx.run_until_parked();
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("{selector} is shown"));
        cx.simulate_click(bounds.center(), Default::default());
        cx.run_until_parked();
    }

    fn is_open(window: WindowHandle<Shell>, cx: &mut VisualTestContext) -> bool {
        window
            .update(cx, |shell, _, _| shell.clone_dialog.is_some())
            .unwrap()
    }

    #[gpui::test]
    fn the_folder_name_follows_the_url_until_it_is_edited(cx: &mut TestAppContext) {
        let (_temp, main, _) = repo();
        let (window, view) = open(cx, &main);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let (url, name) = view.read_with(cx, |view, _| (view.url.clone(), view.name.clone()));
        let text = |input: &Entity<Input>, cx: &mut VisualTestContext| {
            input.read_with(cx, |input, _| input.content.to_string())
        };
        assert_eq!(
            view.read_with(cx, |view, _| view.parent.clone()),
            Path::new(&main).parent().unwrap(),
            "a clone goes beside the project in front"
        );

        set(&url, "https://example.com/owner/first.git", cx);
        assert_eq!(text(&name, cx), "first");
        set(&url, "git@example.com:owner/second.git", cx);
        assert_eq!(text(&name, cx), "second");

        set(&name, "mine", cx);
        set(&url, "https://example.com/owner/third.git", cx);
        assert_eq!(text(&name, cx), "mine", "an edited name is kept");
    }

    #[gpui::test]
    fn cloning_opens_the_new_folder_as_the_project_in_front(cx: &mut TestAppContext) {
        let (_temp, main, _) = repo();
        let (window, view) = open(cx, &main);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let (url, name) = view.read_with(cx, |view, _| (view.url.clone(), view.name.clone()));
        let base = Path::new(&main).parent().unwrap().to_path_buf();

        // The repository's own folder is taken: nothing is cloned over it.
        set(&url, &format!("file://{main}"), cx);
        assert!(
            view.read_with(cx, |view, cx| view.problem(cx))
                .is_some_and(|problem| problem.contains("already exists")),
        );
        click(cx, "clone-dialog-clone");
        assert!(is_open(window, cx));
        assert_eq!(std::fs::read_dir(&base).unwrap().count(), 1);

        set(&name, "copy", cx);
        assert_eq!(view.read_with(cx, |view, cx| view.problem(cx)), None);
        click(cx, "clone-dialog-clone");
        let copy = base.join("copy");
        assert!(!is_open(window, cx), "the dialog closes after the clone");
        assert!(copy.join("README.md").is_file());
        let copy = copy.to_string_lossy().into_owned();
        window
            .update(cx, |shell, _, _| {
                assert_eq!(shell.workspace.project, copy);
                assert!(shell.workspace.projects.contains(&copy));
            })
            .unwrap();
    }

    #[gpui::test]
    fn choosing_a_folder_changes_where_the_clone_goes(cx: &mut TestAppContext) {
        let (_temp, main, _) = repo();
        let (window, view) = open(cx, &main);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let url = view.read_with(cx, |view, _| view.url.clone());
        let beside = Path::new(&main).parent().unwrap().to_path_buf();
        let elsewhere = tempfile::tempdir().unwrap();
        let chosen = elsewhere.path().canonicalize().unwrap();
        let parent = |cx: &mut VisualTestContext| view.read_with(cx, |view, _| view.parent.clone());

        // Leaving the picker without a folder keeps the one shown.
        click(cx, "clone-dialog-choose");
        assert!(cx.did_prompt_for_paths());
        cx.simulate_path_prompt_response(|options| {
            assert!(options.directories);
            assert!(!options.files && !options.multiple);
            None
        });
        cx.run_until_parked();
        assert_eq!(parent(cx), beside);

        click(cx, "clone-dialog-choose");
        cx.simulate_path_prompt_response(|_| Some(vec![chosen.clone()]));
        cx.run_until_parked();
        assert_eq!(parent(cx), chosen);

        // The name taken beside the project is free in the chosen folder.
        set(&url, &format!("file://{main}"), cx);
        click(cx, "clone-dialog-clone");
        assert!(chosen.join("project/README.md").is_file());
        assert!(!is_open(window, cx));
    }

    #[gpui::test]
    fn a_failed_clone_keeps_the_dialog_open_with_what_went_wrong(cx: &mut TestAppContext) {
        let (_temp, main, _) = repo();
        let (window, view) = open(cx, &main);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let url = view.read_with(cx, |view, _| view.url.clone());
        let base = Path::new(&main).parent().unwrap().to_path_buf();

        // A URL that is not one says so only once the user asks for the clone.
        set(&url, "not a url", cx);
        assert_eq!(view.read_with(cx, |view, cx| view.problem(cx)), None);
        click(cx, "clone-dialog-clone");
        assert!(view.read_with(cx, |view, cx| view.problem(cx)).is_some());

        let missing = base.join("nowhere/missing");
        set(&url, &format!("file://{}", missing.display()), cx);
        click(cx, "clone-dialog-clone");
        assert!(is_open(window, cx));
        assert!(
            view.read_with(cx, |view, cx| view.problem(cx))
                .is_some_and(|problem| problem.starts_with("Repository not found")),
        );
        assert!(!base.join("missing").exists(), "nothing is left behind");

        click(cx, "clone-dialog-cancel");
        assert!(!is_open(window, cx));
    }

    #[gpui::test]
    fn manual_parent_path_must_be_verified_before_cloning(cx: &mut TestAppContext) {
        let (_temp, main, _) = repo();
        let (window, view) = open(cx, &main);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let (url, parent_input) =
            view.read_with(cx, |view, _| (view.url.clone(), view.parent_input.clone()));
        let elsewhere = tempfile::tempdir().unwrap();
        let chosen = elsewhere.path().canonicalize().unwrap();

        assert!(view.read_with(cx, |view, cx| view.parent_verified(cx)));
        assert_eq!(
            view.read_with(cx, |view, cx| view.primary_label(cx)),
            "Clone"
        );

        set(&url, &format!("file://{main}"), cx);

        // Typing a missing path switches the primary button to Verify and blocks cloning.
        let missing = chosen.join("does-not-exist");
        set(&parent_input, &missing.display().to_string(), cx);
        assert!(!view.read_with(cx, |view, cx| view.parent_verified(cx)));
        assert_eq!(
            view.read_with(cx, |view, cx| view.primary_label(cx)),
            "Verify"
        );
        assert_eq!(view.read_with(cx, |view, cx| view.problem(cx)), None);

        click(cx, "clone-dialog-clone");
        assert!(is_open(window, cx));
        assert!(!view.read_with(cx, |view, cx| view.parent_verified(cx)));
        assert_eq!(
            view.read_with(cx, |view, cx| view.primary_label(cx)),
            "Verify"
        );
        assert!(
            view.read_with(cx, |view, cx| view.problem(cx))
                .is_some_and(|problem| problem.contains("does not exist"))
        );

        // Typing a real folder clears the error and keeps the button as Verify until confirmed.
        set(&parent_input, &chosen.display().to_string(), cx);
        assert_eq!(view.read_with(cx, |view, cx| view.problem(cx)), None);
        assert!(!view.read_with(cx, |view, cx| view.parent_verified(cx)));
        assert_eq!(
            view.read_with(cx, |view, cx| view.primary_label(cx)),
            "Verify"
        );

        // First click verifies the path and turns Verify into Clone without cloning yet.
        click(cx, "clone-dialog-clone");
        assert!(is_open(window, cx));
        assert!(view.read_with(cx, |view, cx| view.parent_verified(cx)));
        assert_eq!(view.read_with(cx, |view, _| view.parent.clone()), chosen);
        assert_eq!(
            view.read_with(cx, |view, cx| view.primary_label(cx)),
            "Clone"
        );
        assert!(!chosen.join("project").exists());

        // Second click actually clones into the verified folder.
        click(cx, "clone-dialog-clone");
        assert!(!is_open(window, cx));
        assert!(chosen.join("project/README.md").is_file());
    }

    #[gpui::test]
    fn pressing_enter_verifies_manual_parent_before_cloning(cx: &mut TestAppContext) {
        let (_temp, main, _) = repo();
        let (window, view) = open(cx, &main);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let (url, parent_input) =
            view.read_with(cx, |view, _| (view.url.clone(), view.parent_input.clone()));
        let first_dir = tempfile::tempdir().unwrap();
        let first = first_dir.path().canonicalize().unwrap();
        let second_dir = tempfile::tempdir().unwrap();
        let second = second_dir.path().canonicalize().unwrap();

        set(&url, &format!("file://{main}"), cx);

        // Pressing Enter in the Clone-into input verifies the path without starting the clone.
        set(&parent_input, &first.display().to_string(), cx);
        assert_eq!(
            view.read_with(cx, |view, cx| view.primary_label(cx)),
            "Verify"
        );
        parent_input.update(cx, |_, cx| cx.emit(crate::input::Submitted));
        cx.run_until_parked();
        assert!(is_open(window, cx));
        assert!(view.read_with(cx, |view, cx| view.parent_verified(cx)));
        assert_eq!(view.read_with(cx, |view, _| view.parent.clone()), first);
        assert_eq!(
            view.read_with(cx, |view, cx| view.primary_label(cx)),
            "Clone"
        );
        assert!(!first.join("project").exists());

        // Submitting from the URL field while the path is unverified also verifies first.
        set(&parent_input, &second.display().to_string(), cx);
        assert_eq!(
            view.read_with(cx, |view, cx| view.primary_label(cx)),
            "Verify"
        );
        url.update(cx, |_, cx| cx.emit(crate::input::Submitted));
        cx.run_until_parked();
        assert!(is_open(window, cx));
        assert!(view.read_with(cx, |view, cx| view.parent_verified(cx)));
        assert_eq!(view.read_with(cx, |view, _| view.parent.clone()), second);
        assert_eq!(
            view.read_with(cx, |view, cx| view.primary_label(cx)),
            "Clone"
        );
        assert!(!second.join("project").exists());

        // Now that it is verified, clicking Clone runs the clone.
        click(cx, "clone-dialog-clone");
        assert!(!is_open(window, cx));
        assert!(second.join("project/README.md").is_file());
    }

    #[gpui::test]
    fn a_running_clone_does_not_report_already_exists(cx: &mut TestAppContext) {
        let (_temp, main, _) = repo();
        let (window, view) = open(cx, &main);
        let cx = &mut VisualTestContext::from_window(window.into(), cx);
        let (url, name) = view.read_with(cx, |view, _| (view.url.clone(), view.name.clone()));
        let base = Path::new(&main).parent().unwrap().to_path_buf();

        set(&url, &format!("file://{main}"), cx);
        set(&name, "unique_copy", cx);
        assert_eq!(view.read_with(cx, |view, cx| view.problem(cx)), None);

        // Simulate a running clone whose destination folder Git has just created.
        std::fs::create_dir(base.join("unique_copy")).unwrap();
        view.update(cx, |view, cx| view.mark_running_for_test(cx));
        cx.run_until_parked();

        assert_eq!(view.read_with(cx, |view, cx| view.problem(cx)), None);
        assert_eq!(
            view.read_with(cx, |view, cx| view.primary_label(cx)),
            "Cloning…"
        );
        assert!(cx.debug_bounds("clone-dialog-error").is_none());
    }
}
