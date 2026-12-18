//! A standalone OS window showing one changed file's side-by-side diff against
//! HEAD, opened from the Commit panel or the Commit dialog.
use crate::{
    change_tree::basename,
    commit_dialog::load_head_diff,
    diff_view::DiffView,
    file_editor::OpenPath,
    shell::{MinimizeWindow, Shell, ZoomWindow},
    theme::{self, background_base, content},
};
use gpui::{
    AnyWindowHandle, App, Bounds, Context, DisplayId, FocusHandle, Focusable, KeyBinding,
    KeyDownEvent, Pixels, SharedString, Task, TitlebarOptions, Window, WindowBounds, WindowHandle,
    WindowOptions, actions, div, point, prelude::*, px, size,
};
use std::path::PathBuf;

const KEY_CONTEXT: &str = "DiffWindow";
const MIN_WIDTH: f32 = 640.;
const MIN_HEIGHT: f32 = 420.;
const SCREEN_FRACTION: f32 = 0.8;

actions!(diff_window, [Close]);

pub(crate) fn bind(cx: &mut App) {
    let modifier = if cfg!(target_os = "macos") {
        "cmd"
    } else {
        "ctrl"
    };
    cx.bind_keys([
        KeyBinding::new(&format!("{modifier}-w"), Close, Some(KEY_CONTEXT)),
        KeyBinding::new("escape", Close, Some(KEY_CONTEXT)),
    ]);
}

pub(crate) fn window_title(relative: &str) -> String {
    format!("{} — Diff", basename(relative))
}

/// Centered at 80% of the display `window` sits on (or the primary display).
fn window_bounds(window: &Window, cx: &App) -> (Option<DisplayId>, Bounds<Pixels>) {
    let display = window.display(cx).or_else(|| cx.primary_display());
    match display {
        Some(display) => {
            let area = display.visible_bounds();
            let width = (area.size.width * SCREEN_FRACTION)
                .max(px(MIN_WIDTH))
                .min(area.size.width);
            let height = (area.size.height * SCREEN_FRACTION)
                .max(px(MIN_HEIGHT))
                .min(area.size.height);
            let origin = point(
                area.origin.x + (area.size.width - width) / 2.,
                area.origin.y + (area.size.height - height) / 2.,
            );
            (Some(display.id()), Bounds::new(origin, size(width, height)))
        }
        None => (None, Bounds::centered(None, size(px(1180.), px(800.)), cx)),
    }
}

/// Opens a new OS window showing `relative`'s diff against HEAD in `cwd`.
/// Deferred so callers inside entity updates or menus release their leases first.
pub(crate) fn open(cwd: String, relative: String, window: &Window, cx: &mut App) {
    let origin = window.window_handle();
    let (display_id, bounds) = window_bounds(window, cx);
    let title = window_title(&relative);
    let window_background = theme::window_backdrop(!theme::is_light());
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(MIN_WIDTH), px(MIN_HEIGHT))),
        display_id,
        app_id: Some("dev.socode.desktop".into()),
        window_background,
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    cx.defer(move |cx| {
        let _ = open_window(cwd, relative, Some(origin), options, cx);
    });
}

fn open_window(
    cwd: String,
    relative: String,
    origin: Option<AnyWindowHandle>,
    options: WindowOptions,
    cx: &mut App,
) -> gpui::Result<WindowHandle<DiffWindow>> {
    cx.open_window(options, move |window, cx| {
        cx.new(|cx| DiffWindow::new(cwd, relative, origin, window, cx))
    })
}

pub(crate) struct DiffWindow {
    diff_view: gpui::Entity<DiffView>,
    origin: Option<AnyWindowHandle>,
    focus: FocusHandle,
    _diff_task: Task<()>,
}

impl Focusable for DiffWindow {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl DiffWindow {
    fn new(
        cwd: String,
        relative: String,
        origin: Option<AnyWindowHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let diff_view = cx.new(DiffView::new);
        diff_view.update(cx, |view, cx| {
            view.allow_split = true;
            view.source_root = Some(cwd.clone());
            view.set_split(true, cx);
        });
        let id: SharedString = format!("diff-window-{relative}").into();
        let diff_task = load_head_diff(diff_view.clone(), PathBuf::from(&cwd), id, relative, cx);
        window.focus(&diff_view.focus_handle(cx), cx);
        window.activate_window();
        Self {
            diff_view,
            origin,
            focus: cx.focus_handle(),
            _diff_task: diff_task,
        }
    }

    #[cfg(test)]
    pub(crate) fn diff_view(&self) -> &gpui::Entity<DiffView> {
        &self.diff_view
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        let close = keys.key == "escape"
            || (keys.modifiers.secondary()
                && !keys.modifiers.alt
                && !keys.modifiers.shift
                && keys.key == "w");
        if close {
            cx.stop_propagation();
            window.remove_window();
        }
    }

    fn open_path(&mut self, event: &OpenPath, _: &mut Window, cx: &mut Context<Self>) {
        let windows = cx.windows();
        let shell = self
            .origin
            .and_then(|handle| handle.downcast::<Shell>())
            .filter(|handle| windows.contains(&(*handle).into()))
            .or_else(|| {
                windows
                    .iter()
                    .copied()
                    .find_map(|handle| handle.downcast::<Shell>())
            });
        let path = event.0.clone();
        if let Some(shell) = shell {
            cx.defer(move |cx| {
                let _ = shell.update(cx, |shell, window, cx| {
                    window.activate_window();
                    shell.open_path(path, window, cx);
                });
            });
        } else if let Some(origin) = self.origin.filter(|handle| windows.contains(handle)) {
            cx.defer(move |cx| {
                let _ = origin.update(cx, |_, window, cx| {
                    window.activate_window();
                    window.dispatch_action(Box::new(OpenPath(path)), cx);
                });
            });
        }
    }

    fn quit(cx: &mut App) {
        let shell = cx
            .windows()
            .into_iter()
            .find_map(|handle| handle.downcast::<Shell>());
        if let Some(shell) = shell {
            cx.defer(move |cx| {
                let _ = shell.update(cx, |shell, window, cx| shell.request_quit(window, cx));
            });
        } else {
            crate::quit(cx);
        }
    }
}

impl Render for DiffWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("diff-window")
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus)
            .on_action(cx.listener(|_, _: &Close, window, _| window.remove_window()))
            .on_action(cx.listener(Self::open_path))
            .on_action(|_: &MinimizeWindow, window, _| window.minimize_window())
            .on_action(|_: &ZoomWindow, window, _| window.zoom_window())
            .on_action(cx.listener(|_, _: &crate::Quit, _, cx| Self::quit(cx)))
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .flex()
            .flex_col()
            .bg(background_base())
            .text_color(content(1.))
            .font_family(crate::fonts::UI)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .child(self.diff_view.clone()),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{EmptyView, VisualTestContext};
    use std::{cell::RefCell, rc::Rc};

    fn settle(cx: &mut gpui::TestAppContext) {
        for _ in 0..5 {
            cx.executor()
                .advance_clock(std::time::Duration::from_millis(300));
            cx.run_until_parked();
        }
    }

    #[test]
    fn window_title_uses_file_basename_and_em_dash() {
        assert_eq!(
            window_title("crates/socode-core/src/store/backup.rs"),
            "backup.rs — Diff"
        );
        assert_eq!(window_title("a.txt"), "a.txt — Diff");
    }

    #[gpui::test]
    fn escape_and_close_shortcut_close_the_diff_window_without_affecting_main_window(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(bind);
        let dir = crate::commit_form::tests::repo();
        let cwd = dir.path().to_string_lossy().to_string();
        let main = cx.update(|cx| {
            cx.open_window(Default::default(), |_, cx| cx.new(|_| EmptyView))
                .unwrap()
        });
        main.update(cx, |_, window, cx| {
            open(cwd.clone(), "a.txt".into(), window, cx);
            open(cwd.clone(), "b.txt".into(), window, cx);
        })
        .unwrap();
        settle(cx);

        let diff_windows: Vec<WindowHandle<DiffWindow>> = cx.update(|cx| {
            cx.windows()
                .into_iter()
                .filter_map(|w| w.downcast::<DiffWindow>())
                .collect()
        });
        assert_eq!(diff_windows.len(), 2);

        // Escape closes the first diff window only.
        {
            let visual = &mut VisualTestContext::from_window(diff_windows[0].into(), cx);
            visual.simulate_keystrokes("escape");
            visual.run_until_parked();
        }
        let remaining = cx.update(|cx| cx.windows());
        assert!(remaining.contains(&main.into()));
        assert!(!remaining.contains(&diff_windows[0].into()));
        assert!(remaining.contains(&diff_windows[1].into()));

        // Cmd+W (Ctrl+W off macOS) closes the second diff window only.
        {
            let close_key = if cfg!(target_os = "macos") {
                "cmd-w"
            } else {
                "ctrl-w"
            };
            let visual = &mut VisualTestContext::from_window(diff_windows[1].into(), cx);
            visual.simulate_keystrokes(close_key);
            visual.run_until_parked();
        }
        let remaining = cx.update(|cx| cx.windows());
        assert_eq!(remaining, vec![main.into()]);
    }

    #[gpui::test]
    fn jump_to_source_forwards_open_path_to_the_origin_window(cx: &mut gpui::TestAppContext) {
        struct Receiver {
            focus: FocusHandle,
            opened: Rc<RefCell<Vec<String>>>,
        }
        impl Render for Receiver {
            fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
                div()
                    .id("origin")
                    .track_focus(&self.focus)
                    .on_action(cx.listener(|this, event: &OpenPath, _, _| {
                        this.opened.borrow_mut().push(event.0.clone());
                    }))
            }
        }

        let dir = crate::commit_form::tests::repo();
        let cwd = dir.path().to_string_lossy().to_string();
        let opened: Rc<RefCell<Vec<String>>> = Default::default();
        let captured = opened.clone();
        let origin = cx.update(|cx| {
            cx.open_window(Default::default(), move |window, cx| {
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus, cx);
                    Receiver {
                        focus,
                        opened: captured,
                    }
                })
            })
            .unwrap()
        });
        origin
            .update(cx, |_, window, cx| {
                open(cwd.clone(), "a.txt".into(), window, cx);
            })
            .unwrap();
        settle(cx);

        let diff_window = cx
            .update(|cx| {
                cx.windows()
                    .into_iter()
                    .find_map(|w| w.downcast::<DiffWindow>())
            })
            .expect("diff window opened");
        let target = diff_window
            .update(cx, |view, _, cx| {
                view.diff_view()
                    .read(cx)
                    .source_target(0)
                    .expect("source target")
            })
            .unwrap();
        diff_window
            .update(cx, |_, window, cx| {
                window.dispatch_action(Box::new(OpenPath(target.clone())), cx);
            })
            .unwrap();
        settle(cx);

        assert_eq!(*opened.borrow(), vec![target]);
    }
}
