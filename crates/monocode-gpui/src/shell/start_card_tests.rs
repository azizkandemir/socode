//! Starting a card from the shell, against the seeded board cache and a
//! real Git repository in a temporary folder (no token, so the monday.com
//! writes fail into a notice): the branch is made in the checkout, the card
//! goes into the chat chosen, the link is recorded and "Start" again goes
//! straight to that chat; a Git error stays in the dialog; the Inbox, a
//! monday note and "Show on Sprint board" lead to the Start dialog and to
//! Sprint mode.
use super::*;
use crate::sprint_board::start_dialog::tests::git_repo;
use gpui::{TestAppContext, VisualTestContext};
use monocode_core::integrations::start::{CardLinks, ChatTarget};

/// The shell in Sprint mode on the seeded board, its project a fresh
/// repository, and a chat in it whose turns fail without a provider.
fn started(
    cx: &mut TestAppContext,
) -> (
    gpui::WindowHandle<Shell>,
    crate::sprint_board::tests::Seeded,
    i64,
) {
    cx.update(|cx| cx.set_reduce_motion(true));
    let (window, _, _) = super::super::tests::window(cx);
    let seeded = crate::sprint_board::tests::seed();
    git_repo(&seeded.project_dir());
    let (data, project) = (seeded.data_dir(), seeded.project_dir());
    let chat = window
        .update(cx, |shell, window, cx| {
            let path = project.to_string_lossy().into_owned();
            let mut summary = locked(&shell.store)
                .unwrap()
                .create("codex", &path)
                .unwrap();
            // Its turns fail at startup, without a real provider.
            summary.provider = "fixture".into();
            summary.title = "Refactor auth".into();
            let id = summary.id;
            shell.add(summary, cx);
            shell.workspace.project = path;
            // Sprint is not on a new bar; these tests put it there.
            shell.workspace.mode_bar.show(AppMode::Sprint);
            shell.set_mode(AppMode::Sprint, window, cx);
            let view = shell.sprint_board.as_ref().unwrap().view.clone();
            view.update(cx, |board, cx| {
                board.set_context(Some(data), Some(project), cx)
            });
            id
        })
        .unwrap();
    cx.run_until_parked();
    (window, seeded, chat)
}

fn git_out(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[gpui::test]
fn start_makes_the_branch_sends_the_card_to_the_chat_and_continue_returns_there(
    cx: &mut TestAppContext,
) {
    let (window, seeded, chat) = started(cx);
    window
        .update(cx, |shell, window, cx| {
            shell.start_sprint_card("1".into(), "201".into(), window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    let visual = &mut VisualTestContext::from_window(window.into(), cx);
    visual.refresh().unwrap();
    assert!(visual.debug_bounds("start-dialog").is_some());
    window
        .update(visual, |shell, _, cx| {
            let dialog = shell.start_card.as_ref().expect("the dialog").view.clone();
            dialog.update(cx, |dialog, cx| {
                assert!(dialog.effective_choices().new_branch);
                dialog.set_chat_target(ChatTarget::OpenChat, cx);
                assert_eq!(dialog.chat, Some(chat));
                dialog.submit(cx);
            });
        })
        .unwrap();
    visual.run_until_parked();
    let project = seeded.project_dir();
    assert_eq!(
        git_out(&project, &["branch", "--show-current"]),
        "FixLoginRedirect/#1",
        "the checkout is on the card's branch"
    );
    window
        .update(visual, |shell, _, _| {
            assert!(shell.start_card.is_none(), "the dialog closed");
            assert_eq!(shell.workspace.mode, AppMode::Dev);
            assert_eq!(shell.workspace.active, Some(chat));
            let links = CardLinks::load(&seeded.data_dir());
            let link = links.links("1").last().expect("the card's link").clone();
            assert_eq!(link.session_id, chat);
            assert_eq!(link.branch.as_deref(), Some("FixLoginRedirect/#1"));
            assert_eq!(link.board_id, "201");
            // No token: the monday.com writes became a notice.
            let notice = shell.error.clone().unwrap_or_default();
            assert!(notice.contains("monday.com was not updated"), "{notice}");
        })
        .unwrap();
    // "Start" again goes to the chat instead of the dialog.
    window
        .update(visual, |shell, window, cx| {
            shell.set_mode(AppMode::Sprint, window, cx);
            shell.start_sprint_card("1".into(), "201".into(), window, cx);
            assert!(shell.start_card.is_none());
            assert_eq!(shell.workspace.mode, AppMode::Dev);
            assert_eq!(shell.workspace.active, Some(chat));
        })
        .unwrap();
}

#[gpui::test]
fn a_git_error_stays_in_the_dialog(cx: &mut TestAppContext) {
    let (window, seeded, _) = started(cx);
    window
        .update(cx, |shell, window, cx| {
            shell.start_sprint_card("2".into(), "201".into(), window, cx)
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |shell, _, cx| {
            let dialog = shell.start_card.as_ref().unwrap().view.clone();
            dialog.update(cx, |dialog, cx| {
                dialog.choices.base = Some("no-such-base".into());
                dialog.submit(cx);
            });
        })
        .unwrap();
    window
        .update(cx, |shell, _, cx| {
            let dialog = shell.start_card.as_ref().unwrap().view.read(cx);
            assert!(dialog.busy, "busy while Git runs");
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |shell, _, cx| {
            let dialog = shell.start_card.as_ref().expect("still open").view.clone();
            let dialog = dialog.read(cx);
            assert!(!dialog.busy);
            assert!(dialog.error.is_some(), "the Git error shows");
        })
        .unwrap();
    assert_eq!(
        git_out(&seeded.project_dir(), &["branch", "--show-current"]),
        "main"
    );
}

#[gpui::test]
fn the_inbox_a_monday_note_and_show_on_sprint_board_lead_to_the_board(cx: &mut TestAppContext) {
    let (window, _seeded, _) = started(cx);
    let item = monocode_core::inbox::Item {
        provider: "monday".into(),
        kind: "issue".into(),
        id: "2".into(),
        number: 2,
        title: "Export CSV".into(),
        project_id: "201".into(),
        ..Default::default()
    };
    window
        .update(cx, |shell, window, cx| {
            shell.start_card_from_inbox(&item, window, cx);
            assert!(
                shell.start_card.is_some(),
                "the Inbox opens the Start dialog"
            );
            shell.start_card = None;
            shell.show_card_on_sprint_board("2".into(), window, cx);
            assert_eq!(shell.workspace.mode, AppMode::Sprint);
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |shell, window, cx| {
            let view = shell.sprint_board.as_ref().unwrap().view.clone();
            assert_eq!(view.read(cx).selected_card(), Some("2"));
            shell.set_mode(AppMode::Dev, window, cx);
            let note = monocode_core::monday_note::MondayNote {
                board: "200".into(),
                board_name: "Sprint 14".into(),
                mine: true,
                ..Default::default()
            };
            shell.open_monday_note_board(&note, window, cx);
            assert_eq!(shell.workspace.mode, AppMode::Sprint);
            let board = view.read(cx);
            // The project's binding works from board 200, so it stays.
            assert_eq!(board.focus_board().map(|b| b.id.as_str()), Some("200"));
            assert!(board.only_mine());
        })
        .unwrap();
}

#[gpui::test]
fn a_card_sent_to_my_kanban_opens_there_in_notes(cx: &mut TestAppContext) {
    use crate::sprint_board::send_to_kanban::{Destination, DialogEvent, SendCard, Sent};
    use monocode_core::kanban::{Board, Column, KANBAN, TaskSource};
    let (window, _seeded, _) = started(cx);
    let card = SendCard {
        title: "Export CSV".into(),
        source: TaskSource {
            provider: "monday".into(),
            item_id: "2".into(),
            board_id: "201".into(),
            url: "https://t.monday.com/boards/201/pulses/2".into(),
        },
    };
    // A kanban note of another project than the one in front.
    let note = window
        .update(cx, |shell, _, _| {
            let store = locked(&shell.store).unwrap();
            let note = store.create_note(Some("/elsewhere/plans".into())).unwrap();
            store.set_note_language(&note.id, KANBAN).unwrap();
            let mut upsert = note.upsert(false);
            upsert.title = "Plan".into();
            upsert.body = Board::default().to_json();
            store.upsert_note(&upsert).unwrap().id
        })
        .unwrap();
    window
        .update(cx, |shell, window, cx| {
            shell.open_send_to_kanban(card.clone(), window, cx);
            let dialog = shell.send_kanban.as_ref().unwrap().view.clone();
            dialog.update(cx, |dialog, cx| {
                dialog.set_column(Column::Today, cx);
                dialog.send_to(Destination::Note(note.clone()), cx);
                assert!(matches!(dialog.sent(), Some(Sent::Added { .. })));
            });
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |shell, window, cx| {
            assert!(shell.send_kanban.is_some(), "the confirmation shows");
            let saved = locked(&shell.store)
                .unwrap()
                .get_note(&note)
                .unwrap()
                .unwrap();
            let task = &Board::parse(&saved.body).tasks[0];
            assert_eq!(
                (task.column, task.source.clone()),
                (Column::Today, Some(card.source.clone()))
            );
            let dialog = shell.send_kanban.as_ref().unwrap().view.clone();
            dialog.update(cx, |_, cx| cx.emit(DialogEvent::Open(note.clone())));
            let _ = window;
        })
        .unwrap();
    cx.run_until_parked();
    window
        .update(cx, |shell, _, cx| {
            assert!(shell.send_kanban.is_none());
            assert_eq!(shell.workspace.mode, AppMode::Dev);
            assert_eq!(shell.active_app_view(), Some(app_views::AppView::Notes));
            let notes = shell.notes.as_ref().unwrap().read(cx);
            assert_eq!(notes.selected_note(), Some(note.as_str()));
        })
        .unwrap();
}
