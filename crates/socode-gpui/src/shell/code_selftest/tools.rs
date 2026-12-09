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
                window.debug_bounds("code-tools-row-js-debug").is_some()
            })
            .await;
        self.pause(cx, 500).await;
        let card_gone = self.bounds(cx, "tools-notice").is_none();
        // The name beside a status keeps a width a word fits in.
        let name_width = self
            .bounds(cx, "code-tools-row-basedpyright")
            .map(|bounds| f32::from(bounds.size.width));
        self.shot(cx, "tools-page").await;
        self.record(
            "15",
            "Missing language tools are said in a card whose Show opens the Language tools page",
            told && clicked && page && card_gone,
            json!({
                "card_drawn": told, "show_clicked": clicked, "page_drawn": page,
                "card_gone": card_gone, "row_width": name_width,
            }),
        );
    }
}
