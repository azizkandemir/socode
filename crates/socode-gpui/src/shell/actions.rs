//! The footer's Actions button: a green dot and a count while something of
//! the project runs, and a menu (`run_ui::footer`) of what runs, the
//! project's groups and actions, the focused file's tasks and what ended.
//! The action dialogs `run_ui` opens are shown here, over the window.
use super::*;
use crate::run_ui::{dialog::DialogClosed, footer, scan};
use gpui::{AnyView, EventEmitter};

/// The action dialog or the Find actions dialog, whichever is open.
pub(super) struct ActionDialog {
    view: AnyView,
    _closed: Subscription,
}

impl Shell {
    pub(crate) fn actions_menu(&self, cx: &App) -> Vec<MenuItem> {
        footer::menu_items(&self.workspace.project, cx)
    }

    pub(super) fn run_actions_menu(
        &mut self,
        action: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        footer::pick(action, &self.workspace.project, window, cx);
    }

    pub(super) fn refresh_actions_menu(&mut self, cx: &mut Context<Self>) {
        if let Some(open) = self
            .menu
            .as_ref()
            .filter(|m| m.target == MenuTarget::Actions)
        {
            let menu = open.menu.clone();
            let items = self.actions_menu(cx);
            menu.update(cx, |menu, cx| menu.replace_items(items, cx));
        }
    }

    #[cfg(test)]
    pub(crate) fn actions_menu_items(&self, cx: &App) -> Option<Vec<MenuItem>> {
        self.menu
            .as_ref()
            .filter(|open| open.target == MenuTarget::Actions)
            .map(|open| open.menu.read(cx).items().to_vec())
    }

    #[cfg(test)]
    pub(crate) fn actions_menu_surface(&self, cx: &App) -> Option<Bounds<Pixels>> {
        self.menu
            .as_ref()
            .filter(|open| open.target == MenuTarget::Actions)
            .and_then(|open| open.menu.read(cx).surface_region().get())
    }

    #[cfg(test)]
    pub(crate) fn action_dialog_open(&self) -> bool {
        self.action_dialog.is_some()
    }

    #[cfg(test)]
    pub(crate) fn action_dialog_view(&self) -> Option<AnyView> {
        self.action_dialog
            .as_ref()
            .map(|dialog| dialog.view.clone())
    }

    fn toggle_actions_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu_open(&MenuTarget::Actions) {
            self.close_menu(cx);
        } else {
            let anchor = Anchor::Slot(self.actions_anchor.clone());
            self.open_menu(MenuTarget::Actions, anchor, window, cx);
        }
    }

    /// The footer's button: "Actions", with a green dot and how many things
    /// run while the project has any. A press opens the menu.
    pub(super) fn actions_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let project = self.workspace.project.clone();
        // The menu lists what the scan found; it is ready before the menu is.
        scan::ensure(&project, cx);
        let classic = self.workspace.boxy_layout();
        let running = footer::running_count(&project, cx);
        let menu_open = self.menu_open(&MenuTarget::Actions);
        let outer = if classic { 6. } else { 10. };
        Some(
            div()
                .id("footer-actions")
                .debug_selector(|| "footer-action-menu".to_owned())
                .role(Role::Button)
                .aria_label(if running > 0 {
                    SharedString::from(format!("Actions, {running} running"))
                } else {
                    SharedString::from("Actions")
                })
                .aria_expanded(menu_open)
                .relative()
                .h(px(20.))
                .px(px(if classic { 6. } else { 8. }))
                .gap(px(6.))
                .flex()
                .flex_shrink_0()
                .items_center()
                .whitespace_nowrap()
                .rounded(px(outer))
                .cursor_pointer()
                .text_color(content(if menu_open { 1. } else { 0.55 }))
                .when(menu_open, |d| d.bg(content(0.08)))
                .hover(|s| s.bg(content(0.08)).text_color(content(1.)))
                .child(self.actions_anchor.probe())
                .child(icon("play", 12.).text_color(content(0.55)))
                .child("Actions")
                .when(running > 0, |d| {
                    d.child(div().size(px(6.)).rounded_full().bg(gpui::hsla(
                        142. / 360.,
                        0.6,
                        0.48,
                        1.,
                    )))
                    .child(running.to_string())
                })
                .on_click(cx.listener(|this, _, window, cx| this.toggle_actions_menu(window, cx)))
                .into_any_element(),
        )
    }

    /// Shows one of `run_ui`'s action dialogs until it says it is done.
    pub(crate) fn show_action_dialog<V: Render + EventEmitter<DialogClosed>>(
        &mut self,
        dialog: Entity<V>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_preview(cx);
        if self.menu_open(&MenuTarget::Actions) {
            self.close_menu(cx);
        }
        let closed = cx.subscribe_in(&dialog, window, |this, _, _: &DialogClosed, window, cx| {
            this.close_action_dialog(window, cx)
        });
        self.action_dialog = Some(ActionDialog {
            view: dialog.into(),
            _closed: closed,
        });
        cx.notify();
    }

    pub(super) fn close_action_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.action_dialog.take().is_some() {
            self.focus_active(window, cx);
            cx.notify();
        }
    }

    /// The open action dialog over the whole window.
    pub(super) fn action_modal(
        &self,
        window: &Window,
        _: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.action_dialog.as_ref()?;
        Some(crate::modal::window_overlay(window, dialog.view.clone()).into_any_element())
    }
}
