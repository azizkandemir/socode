//! Copies of claude.ai conversations, read from the account's data export,
//! as sessions of a project (Chats).
//!
//! The export is a manifest of archives, one per category. The one that
//! matters here is `conversations-NNN.zip`, holding `conversations.json`: an
//! array of conversations whose messages form a tree, since editing a prompt
//! or retrying an answer starts a branch. A copy keeps the branch that was
//! shown last, the one ending at the newest message.
//!
//! A copy is history, not a provider session: it has no provider id, so the
//! first new turn hands the earlier conversation to the agent as text, the way
//! any session without one does. Each conversation is copied once; a deleted
//! copy does not come back with a later import.
use super::Store;
use crate::{
    tool::{ToolCall, ToolState},
    transcript::{Row, Transcript},
};
use serde_json::{json, Value};
use std::{collections::HashMap, path::Path};

const FILE: &str = "conversations.json";

/// What became of one conversation of the export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClaudeImport {
    Imported(i64),
    /// Copied by an earlier import.
    Existing,
    /// Nothing the user said is in it.
    Empty,
}

/// The conversations of a `conversations-NNN.zip` from the export, or of the
/// `conversations.json` inside one.
pub fn read_claude_export(path: &Path) -> Result<Vec<Value>, String> {
    let fail = |error: String| format!("{}: {error}", path.display());
    let bytes = std::fs::read(path).map_err(|e| fail(e.to_string()))?;
    let json = if bytes.starts_with(b"PK") {
        use crate::browser::extensions::zip;
        let entries = zip::entries(&bytes).map_err(|e| fail(e.to_string()))?;
        let entry = entries
            .iter()
            .find(|entry| entry.name == FILE || entry.name.ends_with(&format!("/{FILE}")))
            .ok_or_else(|| {
                fail(format!(
                    "no {FILE} inside. Choose the conversations archive of the export."
                ))
            })?;
        zip::read(&bytes, entry).map_err(|e| fail(e.to_string()))?
    } else {
        bytes
    };
    let conversations: Vec<Value> = serde_json::from_slice(&json)
        .map_err(|_| fail("not a list of claude.ai conversations".into()))?;
    if (conversations.iter()).any(|c| !c["chat_messages"].is_array() || !c["uuid"].is_string()) {
        return Err(fail("not a list of claude.ai conversations".into()));
    }
    Ok(conversations)
}

impl Store {
    /// Copies one conversation of the export into `cwd`'s sessions, unless an
    /// earlier import already did.
    pub fn import_claude_conversation(
        &mut self,
        conversation: &Value,
        cwd: &str,
    ) -> Result<ClaudeImport, String> {
        let uuid = (conversation["uuid"].as_str()).ok_or("A conversation has no identifier")?;
        let key = format!("import:claude:{uuid}");
        if self.setting(&key)?.is_some() {
            return Ok(ClaudeImport::Existing);
        }
        let rows = rows(conversation);
        if !rows.iter().any(|row| row.role == "user") {
            return Ok(ClaudeImport::Empty);
        }
        let session = self.create("claude", cwd)?;
        self.write_rows(session.id, 0, &rows)?;
        self.title(session.id, &title(conversation, &rows))?;
        let updated = millis(&conversation["updated_at"])
            .or_else(|| rows.iter().rev().find_map(|row| row.sent_at));
        if let Some(updated) = updated {
            let created = millis(&conversation["created_at"]).unwrap_or(updated);
            self.set_session_times(session.id, created.min(updated), updated)?;
        }
        // Last, so that a copy cut short is made again instead of kept in part.
        self.save_setting(&key, &json!({"session_id": session.id}).to_string())?;
        Ok(ClaudeImport::Imported(session.id))
    }

    /// When the session began and last changed, for history that was not
    /// written today.
    fn set_session_times(&self, id: i64, created: u64, updated: u64) -> Result<(), String> {
        if self.shared.is_some() {
            return self.shared_patch(
                id,
                &[
                    ("created_at", json!(created)),
                    ("updated_at", json!(updated)),
                ],
            );
        }
        self.conn
            .execute(
                "UPDATE native_sessions SET updated_at=?2 WHERE id=?1",
                rusqlite::params![id, updated.min(i64::MAX as u64) as i64],
            )
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

fn millis(value: &Value) -> Option<u64> {
    let at = chrono::DateTime::parse_from_rfc3339(value.as_str()?).ok()?;
    u64::try_from(at.timestamp_millis()).ok()
}

fn title(conversation: &Value, rows: &[Row]) -> String {
    let name = conversation["name"].as_str().unwrap_or("").trim();
    if !name.is_empty() {
        return name.into();
    }
    let prompt = (rows.iter())
        .find(|row| row.role == "user")
        .and_then(|row| row.text.lines().find(|line| !line.trim().is_empty()))
        .unwrap_or("")
        .trim();
    if prompt.is_empty() {
        return "Untitled chat".into();
    }
    let mut short: String = prompt.chars().take(60).collect();
    if short.len() < prompt.len() {
        short.push('…');
    }
    short
}

/// The messages of the branch shown last, oldest first.
fn branch(messages: &[Value]) -> Vec<&Value> {
    let by_id: HashMap<&str, &Value> = (messages.iter())
        .filter_map(|m| Some((m["uuid"].as_str()?, m)))
        .collect();
    let parents: std::collections::HashSet<&str> = (messages.iter())
        .filter_map(|m| m["parent_message_uuid"].as_str())
        .collect();
    // Without the tree (an older export) the list is the conversation.
    if by_id.len() != messages.len() || parents.is_empty() {
        return messages.iter().collect();
    }
    let leaf = (messages.iter())
        .filter(|m| !parents.contains(m["uuid"].as_str().unwrap_or("")))
        .max_by_key(|m| m["created_at"].as_str().unwrap_or(""));
    let mut path = Vec::new();
    let mut next = leaf;
    while let Some(message) = next {
        // A cycle would be a damaged export; stop instead of looping.
        if path.len() == messages.len() {
            break;
        }
        path.push(message);
        next = (message["parent_message_uuid"].as_str()).and_then(|id| by_id.get(id).copied());
    }
    path.reverse();
    path
}

fn begin(transcript: &mut Transcript, role: &str, text: &str, sent_at: Option<u64>) {
    let start = transcript.begin(role);
    transcript.rows[start].sent_at = sent_at;
    transcript.append(text);
}

/// A tool row of the message being read, until the message ends.
struct Open {
    row: usize,
    call: ToolCall,
    id: Option<String>,
    answered: bool,
}

fn rows(conversation: &Value) -> Vec<Row> {
    let empty = Vec::new();
    let messages = conversation["chat_messages"].as_array().unwrap_or(&empty);
    let mut transcript = Transcript::default();
    // An artifact is named when made and referred to by id afterwards.
    let mut artifacts = HashMap::new();
    let mut calls = 0;
    for message in branch(messages) {
        let sent_at = millis(&message["created_at"]);
        let blocks = message["content"].as_array().unwrap_or(&empty);
        let start = transcript.rows.len();
        if message["sender"] == "human" {
            let text = prompt(message, blocks);
            if !text.is_empty() {
                begin(&mut transcript, "user", &text, sent_at);
            }
            continue;
        }
        // Tool rows of this message still waiting for their result.
        let mut open: Vec<Open> = Vec::new();
        for block in blocks {
            match block["type"].as_str().unwrap_or("") {
                "text" => {
                    let text = block["text"].as_str().unwrap_or("");
                    if !text.trim().is_empty() {
                        begin(&mut transcript, "assistant", text, None);
                    }
                }
                "thinking" => {
                    let text = match block["thinking"].as_str() {
                        Some(text) if !text.trim().is_empty() => text.to_owned(),
                        _ => (block["summaries"].as_array().unwrap_or(&empty).iter())
                            .filter_map(|summary| summary["summary"].as_str())
                            .collect::<Vec<_>>()
                            .join("\n"),
                    };
                    if !text.trim().is_empty() {
                        begin(&mut transcript, "reasoning", &text, None);
                    }
                }
                "tool_use" => {
                    calls += 1;
                    let call = tool_call(block, calls, &mut artifacts);
                    let row = transcript.begin("tool");
                    transcript.rows[row].sent_at = None;
                    open.push(Open {
                        row,
                        call,
                        id: block["id"].as_str().map(str::to_owned),
                        answered: false,
                    });
                }
                "tool_result" => {
                    let id = block["tool_use_id"].as_str();
                    let name = block["name"].as_str().unwrap_or("");
                    let original = |call: &ToolCall| {
                        call.display.as_ref().and_then(|d| d["tool"].as_str()) == Some(name)
                    };
                    // Older messages carry no ids: the result answers the
                    // oldest call of its tool that has none yet.
                    let target = (id)
                        .and_then(|id| open.iter().position(|o| o.id.as_deref() == Some(id)))
                        .or_else(|| open.iter().position(|o| !o.answered && original(&o.call)))
                        .or_else(|| open.iter().position(|o| !o.answered));
                    if let Some(Open { call, answered, .. }) = target.map(|ix| &mut open[ix]) {
                        *answered = true;
                        call.output = result_text(block);
                        call.bound_output();
                        if block["is_error"] == true {
                            call.state = ToolState::Failed;
                        }
                    }
                }
                // Context the app added for the model, never shown as chat.
                _ => {}
            }
        }
        for Open { row, call, .. } in open {
            transcript.rows[row].text = serde_json::to_string(&call).unwrap_or_default();
        }
        // Before content blocks, a message was its text alone.
        if transcript.rows.len() == start {
            let text = message["text"].as_str().unwrap_or("");
            if !text.trim().is_empty() {
                begin(&mut transcript, "assistant", text, None);
            }
        }
        if let Some(first) = transcript.rows.get_mut(start) {
            first.sent_at = sent_at;
        }
    }
    transcript.rows
}

/// What the user sent: the text, then what was attached. The export has the
/// text of pasted and text files, and only the names of the others.
fn prompt(message: &Value, blocks: &[Value]) -> String {
    let empty = Vec::new();
    let mut parts: Vec<String> = (blocks.iter())
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .filter(|text| !text.trim().is_empty())
        .map(str::to_owned)
        .collect();
    if parts.is_empty() {
        let text = message["text"].as_str().unwrap_or("");
        if !text.trim().is_empty() {
            parts.push(text.into());
        }
    }
    let mut named = Vec::new();
    for attachment in message["attachments"].as_array().unwrap_or(&empty) {
        let name = attachment["file_name"].as_str().unwrap_or("").trim();
        let name = if name.is_empty() { "pasted text" } else { name };
        named.push(name);
        let content = attachment["extracted_content"].as_str().unwrap_or("");
        if content.trim().is_empty() {
            parts.push(format!("[Attached: {name}]"));
            continue;
        }
        // A fence longer than any run of backticks inside.
        let longest = (content.split(|c| c != '`').map(str::len).max()).unwrap_or(0);
        let fence = "`".repeat(longest.max(2) + 1);
        parts.push(format!(
            "[Attached: {name}]\n{fence}\n{}\n{fence}",
            content.trim_end_matches('\n')
        ));
    }
    for file in message["files"].as_array().unwrap_or(&empty) {
        let name = file["file_name"].as_str().unwrap_or("").trim();
        if !name.is_empty() && !named.contains(&name) {
            named.push(name);
            parts.push(format!("[Attached: {name}]"));
        }
    }
    parts.join("\n\n")
}

/// The call under the name and arguments the transcript draws best: claude.ai's
/// file, shell and artifact tools as the Read, Write, Edit and Bash they are.
fn tool_call(block: &Value, n: usize, artifacts: &mut HashMap<String, String>) -> ToolCall {
    let name = block["name"].as_str().unwrap_or("tool");
    let input = &block["input"];
    let id = match block["id"].as_str() {
        Some(id) if !id.is_empty() => id.to_owned(),
        _ => format!("claude-ai-{n}"),
    };
    let (shown, arguments) = match name {
        "bash_tool" => (
            "Bash",
            json!({"command": input["command"], "description": input["description"]}),
        ),
        "create_file" => (
            "Write",
            json!({"file_path": input["path"], "content": input["file_text"]}),
        ),
        "str_replace" => (
            "Edit",
            json!({"file_path": input["path"], "old_string": input["old_str"], "new_string": input["new_str"]}),
        ),
        "view" => ("Read", json!({"file_path": input["path"]})),
        "web_search" => ("WebSearch", json!({"query": input["query"]})),
        "web_fetch" => ("WebFetch", json!({"url": input["url"]})),
        "artifacts" => {
            let artifact = input["id"].as_str().unwrap_or("");
            if let Some(title) = input["title"].as_str().filter(|t| !t.trim().is_empty()) {
                artifacts.insert(artifact.to_owned(), title.to_owned());
            }
            let title = (artifacts.get(artifact).map(String::as_str))
                .or(Some(artifact).filter(|id| !id.is_empty()))
                .unwrap_or("Artifact");
            match input["command"].as_str().unwrap_or("") {
                "create" | "rewrite" if input["content"].is_string() => (
                    "Write",
                    json!({"file_path": title, "content": input["content"]}),
                ),
                "update" if input["old_str"].is_string() && input["new_str"].is_string() => (
                    "Edit",
                    json!({"file_path": title, "old_string": input["old_str"], "new_string": input["new_str"]}),
                ),
                _ => (name, input.clone()),
            }
        }
        _ => (name, input.clone()),
    };
    let mut call = ToolCall::new(&id, shown);
    call.input = arguments.to_string();
    // Imported activity is historical, never a call still running.
    call.state = ToolState::Completed;
    call.display = Some(json!({"tool": name}));
    call
}

fn result_text(block: &Value) -> String {
    let empty = Vec::new();
    let mut parts = Vec::new();
    for item in block["content"].as_array().unwrap_or(&empty) {
        let text = |key: &str| item[key].as_str().unwrap_or("").trim();
        match item["type"].as_str().unwrap_or("") {
            // A search result: where it is, not the page's text.
            "knowledge" => parts.push(
                [text("title"), text("url")]
                    .into_iter()
                    .filter(|part| !part.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n"),
            ),
            "local_resource" => {
                let name = if text("name").is_empty() {
                    text("file_path")
                } else {
                    text("name")
                };
                parts.push(format!("[File: {name}]"));
            }
            "image" | "image_gallery" => parts.push("[Image]".into()),
            _ => parts.push(text("text").into()),
        }
    }
    parts.retain(|part| !part.is_empty());
    parts.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "00000000-0000-4000-8000-000000000000";

    fn message(id: &str, parent: &str, sender: &str, at: &str, content: Value) -> Value {
        json!({"uuid": id, "parent_message_uuid": parent, "sender": sender, "text": "",
            "created_at": at, "updated_at": at, "content": content,
            "attachments": [], "files": []})
    }

    fn text(text: &str) -> Value {
        json!([{"type": "text", "text": text}])
    }

    fn conversation(uuid: &str, name: &str, messages: Vec<Value>) -> Value {
        json!({"uuid": uuid, "name": name, "summary": "", "account": {"uuid": "a"},
            "created_at": "2025-01-08T09:58:26.608392Z",
            "updated_at": "2025-01-08T10:00:00.000000Z", "chat_messages": messages})
    }

    fn shown(rows: &[Row]) -> Vec<(&str, &str)> {
        (rows.iter())
            .map(|row| (row.role.as_str(), row.text.as_str()))
            .collect()
    }

    fn tool(row: &Row) -> ToolCall {
        serde_json::from_str(&row.text).unwrap()
    }

    #[test]
    fn keeps_the_branch_that_ends_at_the_newest_message() {
        let c = conversation(
            "c",
            "Branches",
            vec![
                message(
                    "q1",
                    ROOT,
                    "human",
                    "2025-01-08T10:00:00Z",
                    text("First try"),
                ),
                message(
                    "a1",
                    "q1",
                    "assistant",
                    "2025-01-08T10:00:01Z",
                    text("Old answer"),
                ),
                message("q2", ROOT, "human", "2025-01-08T10:01:00Z", text("Edited")),
                message(
                    "a2",
                    "q2",
                    "assistant",
                    "2025-01-08T10:01:01Z",
                    text("Answer"),
                ),
                message(
                    "a3",
                    "q2",
                    "assistant",
                    "2025-01-08T10:02:00Z",
                    text("Retried"),
                ),
            ],
        );
        let rows = rows(&c);
        assert_eq!(shown(&rows), [("user", "Edited"), ("assistant", "Retried")]);
        assert_eq!(rows[0].sent_at, Some(1_736_330_460_000));
        assert_eq!(rows[1].sent_at, Some(1_736_330_520_000));
    }

    #[test]
    fn tools_take_their_results_and_context_blocks_are_left_out() {
        let c = conversation(
            "c",
            "Tools",
            vec![
                message("q", ROOT, "human", "2025-01-08T10:00:00Z", text("Go")),
                message(
                    "a",
                    "q",
                    "assistant",
                    "2025-01-08T10:00:01Z",
                    json!([
                        {"type": "injected_prompt_block", "prompt": "hidden"},
                        {"type": "thinking", "thinking": "", "summaries": [{"summary": "Planning"}]},
                        {"type": "tool_use", "id": null, "name": "web_search", "input": {"query": "rust"}},
                        {"type": "tool_use", "id": null, "name": "bash_tool", "input": {"command": "ls"}},
                        {"type": "tool_result", "tool_use_id": null, "name": "bash_tool", "is_error": true,
                            "content": [{"type": "text", "text": "no such file"}]},
                        {"type": "tool_result", "tool_use_id": null, "name": "web_search", "is_error": false,
                            "content": [{"type": "knowledge", "title": "Rust", "url": "https://rust-lang.org", "text": "long page"}]},
                        {"type": "token_budget"},
                        {"type": "text", "text": "Done"},
                    ]),
                ),
            ],
        );
        let rows = rows(&c);
        assert_eq!(
            rows.iter().map(|r| r.role.as_str()).collect::<Vec<_>>(),
            ["user", "reasoning", "tool", "tool", "assistant"]
        );
        assert_eq!(rows[1].text, "Planning");
        let search = tool(&rows[2]);
        assert_eq!(
            (search.name.as_str(), search.state),
            ("WebSearch", ToolState::Completed)
        );
        assert_eq!(search.output, "Rust\nhttps://rust-lang.org");
        let bash = tool(&rows[3]);
        assert_eq!(
            (bash.name.as_str(), bash.state),
            ("Bash", ToolState::Failed)
        );
        assert_eq!(bash.output, "no such file");
        assert!(!rows.iter().any(|row| row.text.contains("hidden")));
    }

    #[test]
    fn artifacts_read_as_files_under_their_title() {
        let c = conversation(
            "c",
            "Artifacts",
            vec![
                message("q", ROOT, "human", "2025-01-08T10:00:00Z", text("Write it")),
                message(
                    "a",
                    "q",
                    "assistant",
                    "2025-01-08T10:00:01Z",
                    json!([
                        {"type": "tool_use", "id": "t1", "name": "artifacts",
                            "input": {"id": "plan", "command": "create", "title": "The plan", "type": "text/markdown", "content": "# Plan"}},
                        {"type": "tool_result", "tool_use_id": "t1", "name": "artifacts", "is_error": false,
                            "content": [{"type": "text", "text": "OK"}]},
                        {"type": "tool_use", "id": "t2", "name": "artifacts",
                            "input": {"id": "plan", "command": "update", "old_str": "Plan", "new_str": "Steps"}},
                    ]),
                ),
            ],
        );
        let rows = rows(&c);
        let made = tool(&rows[1]);
        assert_eq!(made.name, "Write");
        assert_eq!(
            serde_json::from_str::<Value>(&made.input).unwrap(),
            json!({"file_path": "The plan", "content": "# Plan"})
        );
        assert_eq!(made.output, "OK");
        let changed = tool(&rows[2]);
        assert_eq!(changed.name, "Edit");
        assert_eq!(
            serde_json::from_str::<Value>(&changed.input).unwrap(),
            json!({"file_path": "The plan", "old_string": "Plan", "new_string": "Steps"})
        );
    }

    #[test]
    fn a_prompt_carries_what_was_attached() {
        let mut q = message(
            "q",
            ROOT,
            "human",
            "2025-01-08T10:00:00Z",
            text("Read these"),
        );
        q["attachments"] = json!([{"file_name": "notes.txt", "file_type": "txt", "file_size": 9,
            "extracted_content": "a ``` b\n"}]);
        q["files"] = json!([{"file_name": "notes.txt", "file_uuid": "1"}, {"file_name": "photo.png", "file_uuid": "2"}]);
        let rows = rows(&conversation("c", "", vec![q]));
        let prompt: String = rows.iter().map(|row| row.text.as_str()).collect();
        assert_eq!(
            prompt,
            "Read these\n\n[Attached: notes.txt]\n````\na ``` b\n````\n\n[Attached: photo.png]"
        );
        assert_eq!(title(&conversation("c", " ", vec![]), &rows), "Read these");
    }

    fn import_into(mut store: Store) {
        let c = conversation(
            "3953422b",
            "Saved chat",
            vec![
                message("q", ROOT, "human", "2025-01-08T09:58:26Z", text("Question")),
                message(
                    "a",
                    "q",
                    "assistant",
                    "2025-01-08T09:58:40Z",
                    text("Answer"),
                ),
            ],
        );
        let ClaudeImport::Imported(id) = store.import_claude_conversation(&c, "/chats").unwrap()
        else {
            panic!("not imported");
        };
        let sessions = store.sessions().unwrap();
        assert_eq!(sessions.len(), 1);
        let session = &sessions[0];
        assert_eq!((session.id, session.title.as_str()), (id, "Saved chat"));
        assert_eq!(
            (session.provider.as_str(), session.cwd.as_str()),
            ("claude", "/chats")
        );
        assert_eq!(session.provider_id, None);
        assert_eq!(session.updated_at, 1_736_330_400_000);
        let rows = store.load(id).unwrap().rows;
        assert_eq!(
            shown(&rows),
            [("user", "Question"), ("assistant", "Answer")]
        );
        assert_eq!(rows[0].sent_at, Some(1_736_330_306_000));

        assert_eq!(
            store.import_claude_conversation(&c, "/chats").unwrap(),
            ClaudeImport::Existing
        );
        // A deleted copy stays deleted.
        store.delete(id).unwrap();
        assert_eq!(
            store.import_claude_conversation(&c, "/chats").unwrap(),
            ClaudeImport::Existing
        );
        let empty = conversation("empty", "Nothing", vec![]);
        assert_eq!(
            store.import_claude_conversation(&empty, "/chats").unwrap(),
            ClaudeImport::Empty
        );
        assert!(store.sessions().unwrap().is_empty());
    }

    #[test]
    fn imports_once_with_the_conversations_own_dates() {
        import_into(Store::open(Path::new(":memory:")).unwrap());
    }

    #[test]
    fn imports_into_the_desktop_schema() {
        import_into(Store::open_monocode(Path::new(":memory:")).unwrap());
    }

    #[test]
    fn reads_the_archive_and_the_file_inside_it() {
        let dir = tempfile::tempdir().unwrap();
        let json = json!([conversation("c", "One", vec![])]).to_string();
        let plain = dir.path().join("conversations.json");
        std::fs::write(&plain, &json).unwrap();
        assert_eq!(read_claude_export(&plain).unwrap().len(), 1);

        let archive = dir.path().join("conversations-000.zip");
        let zip = crate::browser::extensions::zip::build(&[(FILE, json.as_bytes())]);
        std::fs::write(&archive, zip).unwrap();
        assert_eq!(read_claude_export(&archive).unwrap()[0]["name"], "One");

        let other = dir.path().join("projects-000.zip");
        let zip = crate::browser::extensions::zip::build(&[("projects.json", b"[]")]);
        std::fs::write(&other, zip).unwrap();
        assert!(read_claude_export(&other)
            .unwrap_err()
            .contains("Choose the conversations archive"));
        let wrong = dir.path().join("users.json");
        std::fs::write(&wrong, r#"[{"uuid":"u"}]"#).unwrap();
        assert!(read_claude_export(&wrong).is_err());
    }
}
