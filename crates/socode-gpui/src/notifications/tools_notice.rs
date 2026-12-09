//! A card for a project whose language tools are missing: the language
//! servers and debug adapters its code would use and the machine does not
//! have. It stays until it is answered: Show opens the project's "Language
//! tools" page, where they are installed; "Don't show again" keeps the
//! project quiet from then on. One project is shown at a time.
use crate::theme::*;
use gpui::{
    App, AppContext, Context, Entity, EventEmitter, FontWeight, Global, Render, Role, Window, div,
    prelude::*, px, rgb,
};

/// What a project lacks, as the card says it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Missing {
    pub project: String,
    /// One line per language: "Python: basedpyright, ruff".
    pub lines: Vec<String>,
}

pub(crate) enum ToolsNoticeEvent {
    /// The user asked for the project's page.
    Show(String),
    /// The user wants no more of these for the project.
    Mute(String),
}

#[derive(Default)]
pub(crate) struct ToolsNotice {
    /// The projects waiting to be told about, the one shown first.
    waiting: Vec<Missing>,
}
impl EventEmitter<ToolsNoticeEvent> for ToolsNotice {}

struct Shared(Entity<ToolsNotice>);
impl Global for Shared {}

/// The app's one card, made on first use: features fill it before the
/// window has drawn, and the shell draws it from here.
pub(crate) fn entity(cx: &mut App) -> Entity<ToolsNotice> {
    if let Some(shared) = cx.try_global::<Shared>() {
        return shared.0.clone();
    }
    let notice = cx.new(|_| ToolsNotice::default());
    cx.set_global(Shared(notice.clone()));
    notice
}

/// The card, when it has something to say.
pub(crate) fn visible(cx: &App) -> Option<Entity<ToolsNotice>> {
    let notice = cx.try_global::<Shared>()?.0.clone();
    notice.read(cx).is_visible().then_some(notice)
}

impl ToolsNotice {
    pub(crate) fn is_visible(&self) -> bool {
        !self.waiting.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn shown(&self) -> Option<&Missing> {
        self.waiting.first()
    }

    pub(crate) fn tells_about(&self, project: &str) -> bool {
        self.waiting.iter().any(|known| known.project == project)
    }

    /// Tells about a project, replacing what was said about it before.
    pub(crate) fn show(&mut self, missing: Missing, cx: &mut Context<Self>) {
        self.waiting
            .retain(|known| known.project != missing.project);
        if !missing.lines.is_empty() {
            self.waiting.push(missing);
        }
        cx.notify();
        crate::code_shell::refresh(cx);
    }

    /// Takes a project's card away: it was answered, or its tools arrived.
    pub(crate) fn clear(&mut self, project: &str, cx: &mut Context<Self>) {
        let before = self.waiting.len();
        self.waiting.retain(|known| known.project != project);
        if self.waiting.len() != before {
            cx.notify();
            crate::code_shell::refresh(cx);
        }
    }

    pub(crate) fn answer(&mut self, mute: bool, cx: &mut Context<Self>) {
        let Some(project) = self.waiting.first().map(|shown| shown.project.clone()) else {
            return;
        };
        self.clear(&project, cx);
        cx.emit(match mute {
            true => ToolsNoticeEvent::Mute(project),
            false => ToolsNoticeEvent::Show(project),
        });
    }
}

fn action(id: &'static str, label: &'static str, strong: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.into())
        .role(Role::Button)
        .aria_label(label)
        .h(px(26.))
        .px(px(10.))
        .flex()
        .items_center()
        .rounded_md()
        .cursor_pointer()
        .text_size(px(12.))
        .when(strong, |d| {
            d.bg(content(0.12)).font_weight(FontWeight::MEDIUM)
        })
        .when(!strong, |d| d.text_color(content(0.65)))
        .hover(|d| d.bg(content(0.18)))
        .child(label)
}

impl Render for ToolsNotice {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(shown) = self.waiting.first().cloned() else {
            return div().into_any_element();
        };
        let name = std::path::Path::new(&shown.project)
            .file_name()
            .map_or_else(
                || shown.project.clone(),
                |name| name.to_string_lossy().into_owned(),
            );
        super::surface::toast_frame()
            .id("tools-notice")
            .debug_selector(|| "tools-notice".into())
            .role(Role::Status)
            .child(
                div()
                    .px(px(14.))
                    .py_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(icon("package", 16.).text_color(rgb(0xfbbf24)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(format!("Language tools missing in {name}")),
                            )
                            .child(
                                icon_button("tools-notice-close", "Dismiss", "close").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(project) =
                                            this.waiting.first().map(|shown| shown.project.clone())
                                        {
                                            this.clear(&project, cx);
                                        }
                                    }),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .text_size(px(12.))
                            .line_height(px(18.))
                            .text_color(content(0.7))
                            .children(shown.lines.iter().cloned()),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_end()
                            .gap_2()
                            .child(
                                action("tools-notice-mute", "Don't show again", false)
                                    .on_click(cx.listener(|this, _, _, cx| this.answer(true, cx))),
                            )
                            .child(
                                action("tools-notice-show", "Show", true)
                                    .on_click(cx.listener(|this, _, _, cx| this.answer(false, cx))),
                            ),
                    ),
            )
            .into_any_element()
    }
}
