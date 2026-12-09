//! Bringing the conversations of a claude.ai account into Chats, from the
//! account's data export (`socode_core::store::read_claude_export`).
//!
//! The copies are filed in one folder of Chats, closed, so that years of
//! conversations do not bury the chats made here. Each conversation is
//! copied once, so a newer export adds only what is new.
use super::*;
use socode_core::store::{ClaudeImport, read_claude_export};
use std::path::PathBuf;

/// The folder of Chats the copies are filed in.
pub(super) const FOLDER: &str = "claude.ai";

#[derive(Default)]
struct Outcome {
    imported: Vec<Session>,
    existing: usize,
    empty: usize,
    error: Option<String>,
}

fn import(store: &Database, paths: &[PathBuf], chats: &str) -> Outcome {
    let mut outcome = Outcome::default();
    let mut ids = Vec::new();
    let result = (|| {
        for path in paths {
            for conversation in read_claude_export(path)? {
                // One lock per conversation: the app keeps reading meanwhile.
                match locked(store)?.import_claude_conversation(&conversation, chats)? {
                    ClaudeImport::Imported(id) => ids.push(id),
                    ClaudeImport::Existing => outcome.existing += 1,
                    ClaudeImport::Empty => outcome.empty += 1,
                }
            }
        }
        Ok::<_, String>(())
    })();
    // What was copied before a failure is still shown.
    outcome.error = result.err();
    if !ids.is_empty() {
        match locked(store).and_then(|store| store.sessions()) {
            Ok(sessions) => {
                let ids: HashSet<i64> = ids.into_iter().collect();
                outcome.imported = (sessions.into_iter())
                    .filter(|session| ids.contains(&session.id))
                    .collect();
            }
            Err(error) => outcome.error = Some(error),
        }
    }
    outcome
}

fn count(n: usize) -> String {
    if n == 1 {
        "1 conversation".into()
    } else {
        format!("{n} conversations")
    }
}

impl Shell {
    /// Asks for the export's conversations archives and copies them in.
    pub(super) fn import_claude_chats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Import".into()),
        });
        cx.spawn_in(window, async move |this, cx| match picker.await {
            Ok(Ok(Some(paths))) if !paths.is_empty() => {
                let _ = this.update(cx, |this, cx| this.import_claude_files(paths, cx));
            }
            Ok(Ok(_)) => {}
            error => {
                let _ = this.update(cx, |this, cx| {
                    this.error = Some(format!("Could not choose the export: {error:?}"));
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Copies the conversations of `paths` (each a `conversations-NNN.zip` of
    /// the export, or the `conversations.json` inside one) into Chats.
    pub(super) fn import_claude_files(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        let Some(chats) = crate::chats::folder(cx) else {
            return;
        };
        let store = self.store.clone();
        let folder = chats.clone();
        let work = cx
            .background_executor()
            .spawn(async move { import(&store, &paths, &folder) });
        cx.spawn(async move |this, cx| {
            let outcome = work.await;
            let _ = this.update(cx, |this, cx| {
                this.claude_chats_imported(&chats, outcome, cx)
            });
        })
        .detach();
    }

    fn claude_chats_imported(&mut self, chats: &str, outcome: Outcome, cx: &mut Context<Self>) {
        let ids: Vec<i64> = outcome.imported.iter().map(|session| session.id).collect();
        for session in outcome.imported {
            if !self.order.contains(&session.id) {
                self.order.push(session.id);
            }
            self.session_summaries.insert(session.id, session);
        }
        if !ids.is_empty() {
            self.update_project_groups(chats, cx, |groups| {
                match groups.folders.iter_mut().find(|f| f.name == FOLDER) {
                    Some(folder) => folder.session_ids.extend(&ids),
                    None => {
                        let id = socode_core::mono::new_id();
                        if groups.create_folder(&ids, id.clone()).is_some() {
                            groups.rename_folder(&id, FOLDER);
                            groups.toggle_folder(&id);
                        }
                    }
                }
            });
        }
        let message = match (ids.len(), outcome.existing) {
            (0, 0) => "The export has no conversations to import.".to_owned(),
            (0, existing) => format!(
                "Nothing new: {} already in Chats.",
                if existing == 1 {
                    "1 conversation is".to_owned()
                } else {
                    format!("{existing} conversations are")
                }
            ),
            (imported, 0) => format!("{} now in the {FOLDER} folder of Chats.", count(imported)),
            (imported, existing) => format!(
                "{} now in the {FOLDER} folder of Chats. Skipped {} already there.",
                count(imported),
                count(existing)
            ),
        };
        match outcome.error {
            // Only a failure is an error; what came in is good news.
            Some(error) if ids.is_empty() => {
                self.error = Some(format!("Could not import: {error}"))
            }
            Some(error) => self.error = Some(format!("{message} The import then stopped: {error}")),
            None => (self.notification_state.chats_imported)
                .update(cx, |notice, cx| notice.show(message, cx)),
        }
        self.invalidate_chrome(cx);
        cx.notify();
    }
}
