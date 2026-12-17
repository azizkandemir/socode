//! The floating debug toolbar: the step controls of the current session,
//! over the window, for as long as the session lives and its project is in
//! front. The dock tab's header has the same controls, but only while that
//! tab is the one shown; this bar stays whichever dock tab is in front, or
//! with the dock closed. It sits centered under the title bar until the
//! user drags it by its grip, and stays where it was put.
use super::{sessions, tab::Controls};
use crate::{code_shell::context, popover, theme::*};
use gpui::{
    App, Context, CursorStyle, DragMoveEvent, Entity, EntityId, MouseButton, Pixels, Point, Render,
    Subscription, Window, div, point, prelude::*, px,
};
use socode_core::files::path_key;

/// How far below the window's top edge the bar sits until it is dragged.
const TOP: f32 = TITLE_BAR_HEIGHT + 6.;
/// How much of the bar stays inside the window when it is dragged out.
const KEEP_VISIBLE: f32 = 40.;

/// The grip being dragged.
#[derive(Clone)]
struct ToolbarDrag;
impl Render for ToolbarDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_0()
    }
}

/// The session the bar follows, with its controls.
struct Followed {
    id: EntityId,
    model: Entity<super::model::Model>,
    controls: Entity<Controls>,
    _model: Subscription,
}

pub(super) struct Toolbar {
    followed: Option<Followed>,
    /// Where the user put the bar: its top-left corner in the window.
    at: Option<Point<Pixels>>,
    /// Where in the bar the pointer took it, for the drag under way.
    grab: Option<Point<Pixels>>,
    _debugger: Option<Subscription>,
}

/// Floats the toolbar over the window. Called once, after the sessions.
pub(super) fn init(cx: &mut App) {
    let toolbar = cx.new(Toolbar::new);
    crate::code_shell::overlays::add(toolbar.into(), cx);
}

impl Toolbar {
    fn new(cx: &mut Context<Self>) -> Self {
        let debugger = (sessions::debugger(cx))
            .map(|debugger| cx.observe(&debugger, |this, _, cx| this.follow(cx)));
        let mut this = Self {
            followed: None,
            at: None,
            grab: None,
            _debugger: debugger,
        };
        this.follow(cx);
        this
    }

    /// Follows the session the keys act on, which changes as sessions
    /// start, pause and end.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let model = sessions::current(cx);
        let id = model.as_ref().map(|model| model.entity_id());
        if self.followed.as_ref().map(|followed| followed.id) != id {
            self.followed = model.map(|model| Followed {
                id: model.entity_id(),
                controls: cx.new(|cx| Controls::new(model.clone(), "debug-toolbar", cx)),
                // Its end can hand the keys to another live session.
                _model: cx.observe(&model, |this, _, cx| this.follow(cx)),
                model,
            });
        }
        cx.notify();
    }

    /// The session's controls, while it lives and its project is in front.
    fn shown(&self, cx: &App) -> Option<Entity<Controls>> {
        let followed = self.followed.as_ref()?;
        let model = followed.model.read(cx);
        let front = context::focused_checkout(cx).is_none_or(|focus| {
            model.checkout.project.is_empty()
                || path_key(&focus.project) == path_key(&model.checkout.project)
        });
        (model.live() && front).then(|| followed.controls.clone())
    }

    fn drag_to(&mut self, event: &DragMoveEvent<ToolbarDrag>, window: &Window) {
        let pointer = event.event.position;
        let bounds = event.bounds;
        let grab = *self.grab.get_or_insert(pointer - bounds.origin);
        let viewport = window.viewport_size();
        let keep = px(KEEP_VISIBLE);
        // `max` before `min`: a window narrower or shorter than the bar
        // pins it to the top-left instead of inverting the range.
        let x = (pointer.x - grab.x)
            .min(viewport.width - keep)
            .max(keep - bounds.size.width);
        let y = (pointer.y - grab.y)
            .min(viewport.height - bounds.size.height)
            .max(px(0.));
        self.at = Some(point(x, y));
    }
}

impl Render for Toolbar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(controls) = self.shown(cx) else {
            return div().into_any_element();
        };
        let grip = div()
            .id("debug-toolbar-grip")
            .debug_selector(|| "debug-toolbar-grip".into())
            .h_full()
            .px(px(2.))
            .flex()
            .items_center()
            .cursor(CursorStyle::OpenHand)
            .tooltip(tip("Drag to move"))
            .child(icon("grip-vertical", 12.).text_color(content(0.4)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.grab = None),
            )
            .on_drag(ToolbarDrag, |drag, _, _, cx| cx.new(|_| drag.clone()));
        let bar = div()
            .id("debug-toolbar")
            .debug_selector(|| "debug-toolbar".into())
            .occlude()
            .h(px(30.))
            .pl(px(2.))
            .pr(px(4.))
            .flex()
            .items_center()
            .gap(px(2.))
            .rounded(px(8.))
            .bg(pane_fill())
            .border_1()
            .border_color(content(0.15))
            .shadow(popover::shadow())
            .child(grip)
            .child(controls)
            .on_drag_move::<ToolbarDrag>(cx.listener(
                |this, event: &DragMoveEvent<ToolbarDrag>, window, cx| {
                    this.drag_to(event, window);
                    cx.notify();
                },
            ));
        match self.at {
            Some(at) => div()
                .absolute()
                .left(at.x)
                .top(at.y)
                .child(bar)
                .into_any_element(),
            // A row the window wide that only centers the bar: it has no
            // hitbox, so the clicks beside the bar reach what is under it.
            None => div()
                .absolute()
                .top(px(TOP))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(bar)
                .into_any_element(),
        }
    }
}
