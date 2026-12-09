//! The card that says a project's language tools are missing, and the
//! "Language tools" page it opens. Wants a project whose environment has
//! nothing in it (`run.py --only tools`).
use super::*;

impl Driver {
    pub(super) async fn tools(&mut self, cx: &mut Cx) {
        let told = self
            .until(cx, 20_000, |window, _| {
                window.debug_bounds("tools-notice").is_some()
            })
            .await;
        self.pause(cx, 300).await;
        self.shot(cx, "tools-notice").await;
        let clicked = self.click_on(cx, "tools-notice-show").await;
        let page = self
            .until(cx, 10_000, |window, _| {
                window.debug_bounds("code-tools-row-debugpy").is_some()
            })
            .await;
        self.pause(cx, 500).await;
        let card_gone = self.bounds(cx, "tools-notice").is_none();
        // The name beside a status keeps a width a word fits in.
        let name_width = self
            .bounds(cx, "code-tools-row-basedpyright")
            .map(|bounds| f32::from(bounds.size.width));
        self.shot(cx, "tools-page").await;
        // The page lists the project's languages only: the sample is Python.
        let python_only = self.bounds(cx, "code-tools-row-gopls").is_none();
        self.record(
            "15",
            "Missing language tools are said in a card whose Show opens the Language tools page",
            told && clicked && page && card_gone && python_only,
            json!({
                "card_drawn": told, "show_clicked": clicked, "page_drawn": page,
                "card_gone": card_gone, "row_width": name_width,
                "python_only": python_only,
            }),
        );

        // The same project's "Python environments" dialog.
        let project = self.root.to_string_lossy().into_owned();
        let listed = self
            .app(cx, |_, cx| {
                let page = crate::code_insight::environments_page::PAGE;
                (crate::code_shell::settings::pages_for(&project, cx).iter())
                    .any(|known| known.id == page)
            })
            .unwrap_or(false);
        let project = self.root.to_string_lossy().into_owned();
        let opened = self
            .app(cx, |window, cx| {
                let page = crate::code_insight::environments_page::PAGE;
                crate::code_shell::settings::open(&project, page, window, cx)
            })
            .unwrap_or(false);
        let drawn = self
            .until(cx, 10_000, |window, _| {
                window.debug_bounds("py-env-row-.venv").is_some()
            })
            .await;
        // The dialog takes its place once it was measured, on the next
        // frame: a move of the mouse draws one before anything is clicked.
        self.pause(cx, 300).await;
        self.move_to(cx, point(px(4.), px(4.)), Modifiers::default())
            .await;
        self.pause(cx, 500).await;
        self.shot(cx, "python-environments").await;
        let asked = self.click_on(cx, "project-settings-Delete").await;
        let confirm = self
            .until(cx, 3_000, |window, _| {
                window.debug_bounds("project-settings-Cancel").is_some()
            })
            .await;
        self.shot(cx, "python-environments-confirm").await;
        self.record(
            "15a",
            "A Python project lists the Python environments dialog, which shows the checkout's environment",
            listed && opened && drawn && asked && confirm,
            json!({ "listed": listed, "opened": opened, "row_drawn": drawn, "asked": asked, "confirm": confirm }),
        );
    }
}
