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

/// Padding kept between the Actions menu's left edge and the window edge.
const ACTIONS_MENU_WINDOW_MARGIN: f32 = 8.;

/// Maximum width for trailing row values in the Actions menu: 96 px at the
/// default 240 px width, growing by half of any extra menu width.
pub(super) fn actions_menu_value_max_width(width: f32) -> f32 {
    crate::popover::MENU_VALUE_MAX_WIDTH
        + ((width - crate::workspace::ACTIONS_MENU_DEFAULT_WIDTH).max(0.) / 2.)
}

impl Shell {
    pub(crate) fn actions_menu(&self, cx: &App) -> Vec<MenuItem> {
        footer::menu_items(&self.workspace.project, cx)
    }

    /// Maximum width the Actions menu can take without crossing the window's
    /// 8 px left margin or exceeding 720 px.
    pub(super) fn actions_menu_max_width(&self) -> f32 {
        let viewport_room = (self.viewport_width - ACTIONS_MENU_WINDOW_MARGIN * 2.).max(0.);
        let room = self
            .actions_anchor
            .get()
            .map(|bounds| {
                (f32::from(bounds.right()) - ACTIONS_MENU_WINDOW_MARGIN).min(viewport_room)
            })
            .unwrap_or(viewport_room);
        room.clamp(0., crate::workspace::ACTIONS_MENU_MAX_WIDTH)
    }

    /// The Actions menu's width as drawn: the saved width clamped to the room
    /// available in the window.
    pub(super) fn actions_menu_drawn_width(&self) -> f32 {
        let max = self.actions_menu_max_width();
        let min = crate::workspace::ACTIONS_MENU_MIN_WIDTH.min(max);
        self.workspace.actions_menu_width.clamp(min, max)
    }

    pub(super) fn end_actions_menu_resize(&mut self, cx: &mut Context<Self>) {
        if self.actions_menu_resize.take().is_some() {
            self.persist(cx);
        }
    }

    fn sync_actions_menu_value_max_width(&self, cx: &mut Context<Self>) {
        if let Some(open) = self
            .menu
            .as_ref()
            .filter(|open| open.target == MenuTarget::Actions)
        {
            let max = actions_menu_value_max_width(self.actions_menu_drawn_width());
            open.menu
                .update(cx, |menu, cx| menu.set_value_max_width(max, cx));
        }
    }

    fn reset_actions_menu_width(&mut self, cx: &mut Context<Self>) {
        self.actions_menu_resize = None;
        self.workspace.actions_menu_width = crate::workspace::ACTIONS_MENU_DEFAULT_WIDTH;
        self.sync_actions_menu_value_max_width(cx);
        self.persist(cx);
        cx.notify();
    }

    /// The drag handle along the whole left edge of the open Actions menu.
    pub(super) fn actions_menu_resize_handle(&self, cx: &mut Context<Self>) -> AnyElement {
        div()
            .id("actions-menu-resize")
            .debug_selector(|| "actions-menu-resize".to_owned())
            .group("resize-handle")
            .role(Role::Splitter)
            .aria_label("Resize Actions menu")
            .absolute()
            .top(px(-1.))
            .bottom(px(-1.))
            .left(px(-1.))
            .w(px(6.))
            .cursor(CursorStyle::ResizeLeftRight)
            .child(resize_border(true, self.actions_menu_resize.is_some()))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                    this.actions_menu_resize =
                        Some((event.position.x, this.actions_menu_drawn_width()));
                    cx.stop_propagation();
                    cx.notify();
                }),
            )
            .on_click(cx.listener(|this, event: &gpui::ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    this.reset_actions_menu_width(cx);
                }
            }))
            .into_any_element()
    }

    /// Window-level capture listeners placed inside the Actions menu's popover
    /// so dragging stays live across rows, outside the card, and in whichever
    /// window draws the menu.
    pub(super) fn actions_menu_resize_watch(&self, cx: &Context<Self>) -> AnyElement {
        let shell = cx.entity().downgrade();
        canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                let moves = shell.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture {
                        let _ = moves.update(cx, |this, cx| {
                            if this.drag_actions_menu(event, cx) {
                                cx.stop_propagation();
                            }
                        });
                    }
                });
                let release = shell.clone();
                window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Capture && event.button == MouseButton::Left {
                        let _ = release.update(cx, |this, cx| {
                            if this.actions_menu_resize.is_some() {
                                this.release_resizes(cx);
                            }
                        });
                    }
                });
            },
        )
        .absolute()
        .size_0()
        .into_any_element()
    }

    fn drag_actions_menu(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        let Some((start, width)) = self.actions_menu_resize else {
            return false;
        };
        if event.pressed_button == Some(MouseButton::Left) {
            let width = width - (event.position.x - start).as_f32();
            self.drag_resize(ResizeTarget::ActionsMenu, width, cx);
            self.sync_actions_menu_value_max_width(cx);
        } else {
            self.release_resizes(cx);
        }
        true
    }

    pub(super) fn run_actions_menu(
        &mut self,
        action: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        footer::pick(action, &self.workspace.project, window, cx);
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

    #[cfg(test)]
    pub(crate) fn actions_menu_surface_bounds(&self, cx: &App) -> Option<Bounds<Pixels>> {
        self.menu
            .as_ref()
            .filter(|open| open.target == MenuTarget::Actions)
            .and_then(|open| open.menu.read(cx).surface_region().get())
    }

    #[cfg(test)]
    pub(crate) fn actions_menu_resizing(&self) -> bool {
        self.actions_menu_resize.is_some()
    }

    #[cfg(test)]
    pub(crate) fn actions_menu_saved_width(&self) -> f32 {
        self.workspace.actions_menu_width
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

#[cfg(test)]
mod tests {
    use super::actions_menu_value_max_width;

    #[test]
    fn value_max_width_grows_by_half_the_extra_menu_width() {
        assert_eq!(actions_menu_value_max_width(240.), 96.);
        assert_eq!(actions_menu_value_max_width(480.), 216.);
        assert_eq!(actions_menu_value_max_width(720.), 336.);
        assert_eq!(actions_menu_value_max_width(180.), 96.);
    }
}
