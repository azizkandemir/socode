//! Views a feature floats over the window: the debug toolbar. The shell
//! draws them above its layout and below its menus and dialogs. A view is
//! added once and decides itself whether it shows anything; one with
//! nothing to show draws an empty element.
use gpui::{AnyView, App, Global};

#[derive(Default)]
struct Overlays(Vec<AnyView>);
impl Global for Overlays {}

/// Floats `view` over the window from now on.
pub(crate) fn add(view: AnyView, cx: &mut App) {
    cx.default_global::<Overlays>().0.push(view);
    super::refresh(cx);
}

/// The floating views, in the order they were added.
pub(crate) fn views(cx: &App) -> Vec<AnyView> {
    cx.try_global::<Overlays>()
        .map(|overlays| overlays.0.clone())
        .unwrap_or_default()
}
