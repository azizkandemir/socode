//! Scratch files through a real shell: the tab in the right panel, a new
//! scratch opening in a file pane, and the checkout its runs are given.
use super::{tests::window, *};
use crate::{
    code_shell::{
        context::{self, Checkout},
        panel_tabs,
    },
    scratches,
};
use gpui::{TestAppContext, VisualTestContext, WindowHandle};
use socode_core::scratches::load_settings;

fn feature<R>(
    window: WindowHandle<Shell>,
    cx: &mut VisualTestContext,
    f: impl FnOnce(&mut Window, &mut App) -> R,
) -> R {
    cx.update_window(window.into(), |_, window, cx| f(window, cx))
        .unwrap()
}

#[gpui::test]
fn the_scratches_tab_is_added_from_the_strip_and_a_scratch_runs_where_it_is_told(
    cx: &mut TestAppContext,
) {
    let data = tempfile::tempdir().unwrap();
    let data_dir = data.path().canonicalize().unwrap();
    let (window, _, session) = window(cx);
    cx.update(|cx| {
        cx.set_reduce_motion(true);
        scratches::install(data_dir.clone(), cx);
    });
    let visual = &mut VisualTestContext::from_window(window.into(), cx);
    window
        .update(visual, |shell, w, cx| {
            shell.open(session, w, cx);
            shell.set_right_panel_open(true, w, cx);
        })
        .unwrap();
    visual.run_until_parked();
    let press = |id: &'static str, cx: &mut VisualTestContext| {
        let at = cx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("{id}"))
            .center();
        cx.simulate_click(at, gpui::Modifiers::none());
        cx.run_until_parked();
    };

    // No tab until the strip's menu adds it.
    visual.update(|_, cx| {
        assert_eq!(scratches::tab_shown(cx), Some(false));
        assert!(!panel_tabs::is_shown(scratches::TAB, cx));
    });
    window
        .update(visual, |shell, window, cx| {
            let panel = shell.right_panel.clone().expect("the right panel");
            panel.update(cx, |panel, cx| {
                panel.open_strip_menu(gpui::point(px(40.), px(40.)), window, cx)
            });
        })
        .unwrap();
    visual.run_until_parked();
    press("menu-action-scratches", visual);
    visual.update(|_, cx| assert!(panel_tabs::is_shown(scratches::TAB, cx)));
    assert!(load_settings(&data_dir).show_tab);

    assert!(feature(window, visual, |window, cx| {
        panel_tabs::reveal(scratches::TAB, window, cx)
    }));
    visual.run_until_parked();
    assert!(visual.debug_bounds("scratches-pane").is_some());

    // The tree's New File lists the scratch types.
    press("explorer-new-file", visual);
    press("menu-action-new:json", visual);
    let dir = data_dir.join("scratches");
    let scratch = dir.join("scratch.json");
    assert!(scratch.is_file());
    let focused = |cx: &mut VisualTestContext| {
        cx.run_until_parked();
        cx.update(|_, cx| context::focused_file(cx).expect("a focused file"))
    };
    // In the project of the pane it opened in, until told otherwise.
    let opened = focused(visual);
    assert_eq!(opened.path, scratch.to_string_lossy());
    assert!(!opened.checkout.project.is_empty());

    let choose = |folder: Option<&str>, cx: &mut VisualTestContext| {
        let folder = folder.map(str::to_owned);
        feature(window, cx, |window, cx| {
            scratches::set_run_folder(&scratch, folder, window, cx)
        });
        focused(cx).checkout
    };
    // An open project's folder runs as that project.
    let other = match opened.checkout.project.as_str() {
        "/work/monocode" => "/work/another-project",
        _ => "/work/monocode",
    };
    assert_eq!(
        choose(Some(other), visual),
        Checkout {
            project: other.into(),
            folder: other.into(),
        }
    );
    assert_eq!(
        load_settings(&data_dir).run_root(&scratch, &dir),
        Some(other)
    );
    // Any other folder is run from the project the scratch is open in.
    let folder = data_dir.to_string_lossy().into_owned();
    assert_eq!(
        choose(Some(&folder), visual),
        Checkout {
            project: opened.checkout.project.clone(),
            folder: folder.clone(),
        }
    );
    assert_eq!(choose(None, visual), opened.checkout);
    assert!(load_settings(&data_dir).run_roots.is_empty());

    // The strip's menu takes the tab out again.
    visual.update(|_, cx| scratches::set_tab_shown(false, cx));
    visual.run_until_parked();
    visual.update(|_, cx| assert!(!panel_tabs::is_shown(scratches::TAB, cx)));
    assert!(!load_settings(&data_dir).show_tab);
    assert!(visual.debug_bounds("scratches-pane").is_none());
}

#[gpui::test]
fn a_right_click_on_the_strip_or_the_bar_beside_it_lists_every_tab(cx: &mut TestAppContext) {
    use crate::right_panel::RightTab;
    for classic in [true, false] {
        let data = tempfile::tempdir().unwrap();
        let data_dir = data.path().canonicalize().unwrap();
        let (window, _, session) = window(cx);
        cx.update(|cx| {
            cx.set_reduce_motion(true);
            scratches::install(data_dir.clone(), cx);
        });
        let visual = &mut VisualTestContext::from_window(window.into(), cx);
        window
            .update(visual, |shell, w, cx| {
                shell.workspace.classic_layout = classic;
                shell.workspace.new_layout_boxy = false;
                shell.workspace.right_panel_width = 600.;
                shell.open(session, w, cx);
                shell.set_right_panel_open(true, w, cx);
            })
            .unwrap();
        visual.run_until_parked();
        let strip = match classic {
            true => "right-panel-corner-tabs",
            false => "right-panel-tabs",
        };
        let bounds = |cx: &mut VisualTestContext| {
            cx.debug_bounds(strip).unwrap_or_else(|| panic!("{strip}"))
        };
        let pick =
            |at: gpui::Point<gpui::Pixels>, row: &'static str, cx: &mut VisualTestContext| {
                cx.simulate_mouse_move(at, None, Default::default());
                cx.run_until_parked();
                cx.simulate_mouse_down(at, gpui::MouseButton::Right, Default::default());
                cx.simulate_mouse_up(at, gpui::MouseButton::Right, Default::default());
                cx.run_until_parked();
                for listed in ["files", "graph", "worktrees", "scratches"] {
                    let listed: &'static str = format!("menu-action-{listed}").leak();
                    assert!(cx.debug_bounds(listed).is_some(), "{listed} from {strip}");
                }
                let row = cx.debug_bounds(row).expect(row).center();
                cx.simulate_click(row, gpui::Modifiers::none());
                cx.run_until_parked();
            };
        let tabs = |cx: &mut VisualTestContext| {
            window
                .update(cx, |shell, _, cx| {
                    shell.right_panel.as_ref().unwrap().read(cx).tabs()
                })
                .unwrap()
        };

        // On the tabs themselves: Scratches joins the strip.
        let on_tabs = bounds(visual).center();
        pick(on_tabs, "menu-action-scratches", visual);
        visual.update(|_, cx| assert!(panel_tabs::is_shown(scratches::TAB, cx), "{strip}"));

        // On the empty bar after them: History leaves it, and is saved so.
        let bar = visual.debug_bounds("right-panel-bar").expect("the bar");
        assert!(bar.size.width > px(8.), "{strip}: {bar:?}");
        let beside = gpui::point(bar.left() + px(12.), bar.center().y);
        pick(beside, "menu-action-graph", visual);
        assert!(!tabs(visual).contains(&RightTab::Graph), "{strip}");
        assert!(tabs(visual).contains(&RightTab::Worktrees));
        window
            .update(visual, |shell, _, _| {
                assert_eq!(shell.workspace.right_panel_hidden, [RightTab::Graph]);
            })
            .unwrap();
        // Picked again, History is back.
        pick(beside, "menu-action-graph", visual);
        assert!(tabs(visual).contains(&RightTab::Graph), "{strip}");
        window
            .update(visual, |shell, _, _| {
                assert!(shell.workspace.right_panel_hidden.is_empty())
            })
            .unwrap();
    }
}
