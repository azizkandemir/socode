//! Scratch files: the tab added from the strip's menu, a scratch made from
//! the tree's New File, and the folder it runs in, driven through the
//! window's own event path and pictured at each step.
use super::*;
use crate::{code_shell::panel_tabs, scratches};
use socode_core::code::{run::RunInfo, services::services};

/// What the scratch prints: the folder it was started in.
const PROGRAM: &str = "import os\n\nprint(\"cwd\", os.getcwd())\n";

impl Driver {
    async fn right_click_on(&self, cx: &mut Cx, selector: &str) -> bool {
        let Some(bounds) = self.bounds(cx, selector) else {
            return false;
        };
        self.press(
            cx,
            bounds.center(),
            MouseButton::Right,
            Modifiers::default(),
        )
        .await;
        self.pause(cx, 400).await;
        true
    }

    /// Runs the file in front from its header and returns the ended run
    /// with its output.
    async fn run_scratch(&self, cx: &mut Cx) -> Option<(RunInfo, String)> {
        let known: Vec<_> = (services().runs().list().iter())
            .map(|info| info.id)
            .collect();
        if !self.click_on(cx, "file-header-run-file").await {
            return None;
        }
        for _ in 0..300 {
            self.pause(cx, 100).await;
            let new = (services().runs().list().into_iter())
                .find(|info| !known.contains(&info.id) && !info.state.is_running());
            if let Some(info) = new {
                // The tail is fed from the terminal a moment behind the exit.
                self.pause(cx, 400).await;
                let output = (services().runs().output(info.id, 0))
                    .map_or(String::new(), |output| output.text);
                return Some((info, output));
            }
        }
        None
    }

    pub(super) async fn scratches(&mut self, cx: &mut Cx) {
        // A fresh data directory starts on the welcome screen, and the plain
        // environment has no language tools: both lie over the panel.
        self.shell(cx, |shell, window, cx| {
            shell.onboarding = None;
            shell.invalidate_chrome(cx);
            shell.update_chat_visibility(cx);
            // Wide enough to leave bar between the tabs and the corner.
            shell.workspace.right_panel_width = 460.;
            shell.set_right_panel_open(true, window, cx)
        });
        self.until(cx, 8_000, |window, _| {
            window.debug_bounds("tools-notice-mute").is_some()
        })
        .await;
        self.click_on(cx, "tools-notice-mute").await;
        self.pause(cx, 800).await;

        // The empty bar beside the tabs opens the strip's menu.
        let bar = self.bounds(cx, "right-panel-bar");
        let menu = bar.is_some_and(|bar| bar.size.width > px(16.))
            && self.right_click_on(cx, "right-panel-bar").await;
        let listed: Vec<bool> = ["files", "graph", "worktrees", "scratches"]
            .iter()
            .map(|tab| self.bounds(cx, &format!("menu-action-{tab}")).is_some())
            .collect();
        self.shot(cx, "scratches-strip-menu").await;
        let picked = self.click_on(cx, "menu-action-scratches").await;
        self.pause(cx, 800).await;
        let added = self
            .app(cx, |_, cx| panel_tabs::is_shown(scratches::TAB, cx))
            .unwrap_or(false);
        // A right click on a tab itself opens the same menu.
        let on_tab = self.right_click_on(cx, scratches::TAB).await
            && self.bounds(cx, "menu-action-scratches").is_some();
        self.keys(cx, "escape").await;
        self.pause(cx, 300).await;
        self.record(
            "c1",
            "a right click on the bar beside the panel's tabs, and on a tab, lists every tab; Scratches joins the strip",
            menu && listed.iter().all(|listed| *listed) && picked && added && on_tab,
            json!({
                "bar": format!("{bar:?}"), "menu_from_bar": menu, "listed": listed,
                "picked": picked,
                "tab_added": added, "menu_from_tab": on_tab,
            }),
        );

        // The tree's New File offers the scratch types.
        let menu_closed = self.bounds(cx, "menu-action-scratches").is_none();
        let tab = self.click_on(cx, scratches::TAB).await;
        self.pause(cx, 600).await;
        let pane = self.bounds(cx, "scratches-pane").is_some();
        let types = self.click_on(cx, "explorer-new-file").await;
        self.pause(cx, 400).await;
        self.shot(cx, "scratches-new-menu").await;
        let python = self.click_on(cx, "menu-action-new:python").await;
        self.pause(cx, 1200).await;
        let scratch = self
            .app(cx, |_, cx| context::focused_file(cx).map(|file| file.path))
            .flatten();
        let made = scratch
            .as_deref()
            .is_some_and(|path| path.ends_with("/scratches/scratch.py"));
        self.record(
            "c2",
            "the Scratches tab opens and its New File makes a Python scratch that opens in the editor",
            tab && pane && types && python && made,
            json!({
                "menu_closed_by_escape": menu_closed, "tab_clicked": tab,
                "pane_drawn": pane, "types_opened": types,
                "python_picked": python, "focused": scratch,
            }),
        );
        let Some(scratch) = scratch.filter(|_| made) else {
            return;
        };

        // The editor takes the text from the disk within its next look.
        let written = std::fs::write(&scratch, PROGRAM).is_ok();
        self.pause(cx, 3500).await;
        let shown = self.text(cx).contains("os.getcwd()");
        self.shot(cx, "scratches-tab").await;

        // With no folder chosen it runs in the project it is open in.
        let root = self.root.to_string_lossy().into_owned();
        let first = self.run_scratch(cx).await;
        self.shot(cx, "scratches-run-in-project").await;
        let in_project = first
            .as_ref()
            .is_some_and(|(_, output)| output.contains(&format!("cwd {root}")));
        self.record(
            "c3",
            "a scratch with no folder of its own runs in the project it is open in",
            written && shown && in_project,
            json!({
                "written": written, "shown_in_editor": shown,
                "output": first.as_ref().map(|(_, output)| output.clone()),
                "cwd": first.as_ref().map(|(info, _)| info.spawn.cwd.clone()),
            }),
        );

        // Its row's menu chooses the folder: Run In, with the open projects.
        let row = self.right_click_on(cx, "explorer-row-scratch.py").await;
        let run_in = self.bounds(cx, "menu-action-extra:run-in");
        if let Some(run_in) = run_in {
            self.move_to(cx, run_in.center(), Modifiers::default())
                .await;
        }
        self.pause(cx, 600).await;
        let offered = self
            .bounds(cx, "menu-action-extra:run-in:project")
            .is_some();
        self.shot(cx, "scratches-run-in-menu").await;
        let project_row = format!("menu-action-extra:run-in:folder:{root}");
        let chosen = self.click_on(cx, &project_row).await;
        self.pause(cx, 500).await;
        let path = PathBuf::from(&scratch);
        let saved = {
            let path = path.clone();
            self.app(cx, move |_, cx| scratches::run_folder(&path, cx))
                .flatten()
        };
        self.record(
            "c4",
            "a scratch's row offers Run In with the open projects, and the one picked is kept for it",
            row && run_in.is_some() && offered && chosen && saved.as_deref() == Some(root.as_str()),
            json!({
                "row_menu": row, "run_in_row": run_in.is_some(), "choices_offered": offered,
                "project_picked": chosen, "kept": saved,
            }),
        );

        // Any other folder is chosen in the system's folder dialog, which
        // the window's events do not reach: it is set as that dialog would.
        let elsewhere = (self.root.parent())
            .map(|parent| parent.join("elsewhere"))
            .unwrap_or_default();
        let made = std::fs::create_dir_all(&elsewhere).is_ok();
        let folder = elsewhere.to_string_lossy().into_owned();
        {
            let (path, folder) = (path.clone(), folder.clone());
            self.app(cx, move |window, cx| {
                scratches::set_run_folder(&path, Some(folder), window, cx)
            });
        }
        self.pause(cx, 500).await;
        let second = self.run_scratch(cx).await;
        self.shot(cx, "scratches-run-in-folder").await;
        let in_folder = second
            .as_ref()
            .is_some_and(|(_, output)| output.contains(&format!("cwd {folder}")));
        self.record(
            "c5",
            "a scratch given another folder runs there",
            made && in_folder,
            json!({
                "folder": folder,
                "output": second.as_ref().map(|(_, output)| output.clone()),
                "cwd": second.as_ref().map(|(info, _)| info.spawn.cwd.clone()),
            }),
        );
    }
}
