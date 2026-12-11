//! Per-project watch expressions, persisted with the workspace beside
//! breakpoints (`debug-watches` code setting). Only expression strings are
//! saved; runtime values and DAP variable references are never persisted.
use crate::code_shell::{
    self,
    context::{self, CodeEvent},
    settings::{self, PageHost},
};
use gpui::{App, AppContext, Entity, EventEmitter, Global, Task};
use serde_json::{Value, json};
use socode_core::files::path_key;
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

/// The key a project's watch expressions are saved under in its code settings.
pub(super) const PAGE: &str = "debug-watches";
const PERSIST_DELAY: Duration = Duration::from_millis(400);

#[derive(Clone, Debug)]
pub(super) struct WatchesChanged {
    pub project: String,
}

pub(super) struct WatchHub;
impl EventEmitter<WatchesChanged> for WatchHub {}

#[derive(Default)]
struct State {
    /// Watch expressions keyed by normalized project path (`path_key`).
    by_project: HashMap<String, Vec<String>>,
    dirty: HashSet<String>,
    persist: Option<Task<()>>,
    hub: Option<Entity<WatchHub>>,
}
impl Global for State {}

fn ensure_hub(cx: &mut App) -> Entity<WatchHub> {
    if let Some(hub) = cx.try_global::<State>().and_then(|state| state.hub.clone()) {
        return hub;
    }
    let hub = cx.new(|_| WatchHub);
    cx.default_global::<State>().hub = Some(hub.clone());
    hub
}

pub(super) fn hub(cx: &mut App) -> Entity<WatchHub> {
    ensure_hub(cx)
}

pub(super) fn init(cx: &mut App) {
    ensure_hub(cx);
    let events = context::events(cx);
    cx.subscribe(&events, |_, event: &CodeEvent, cx| {
        if let CodeEvent::ProjectOpened(project) = event {
            restore(project, cx);
        }
    })
    .detach();
    for project in context::snapshot(cx).projects {
        restore(&project, cx);
    }
}

/// Loads saved watch expressions for `project` from its workspace code settings.
pub(super) fn restore(project: &str, cx: &mut App) {
    if project.is_empty() {
        return;
    }
    let key = path_key(project);
    let expressions = settings::value(project, PAGE, cx)
        .map(|saved| parse_json(&saved))
        .unwrap_or_default();
    let changed = {
        let state = cx.default_global::<State>();
        let prev = state.by_project.get(&key).cloned().unwrap_or_default();
        if expressions.is_empty() {
            state.by_project.remove(&key);
        } else {
            state.by_project.insert(key, expressions.clone());
        }
        prev != expressions
    };
    if changed {
        announce(project, cx);
    }
}

pub(super) fn list(project: &str, cx: &App) -> Vec<String> {
    if project.is_empty() {
        return Vec::new();
    }
    let key = path_key(project);
    cx.try_global::<State>()
        .and_then(|state| state.by_project.get(&key))
        .cloned()
        .unwrap_or_default()
}

fn normalize_expression(expression: &str) -> Option<String> {
    if expression.trim().is_empty() {
        return None;
    }
    if expression.contains('\n') {
        Some(expression.to_owned())
    } else {
        Some(expression.trim().to_owned())
    }
}

/// Adds a watch expression to `project`. Empty expressions and exact duplicates
/// are ignored; returns true if the list changed.
pub(super) fn add(project: &str, expression: String, cx: &mut App) -> bool {
    let Some(stored) = (!project.is_empty())
        .then(|| normalize_expression(&expression))
        .flatten()
    else {
        return false;
    };
    let key = path_key(project);
    let added = {
        let state = cx.default_global::<State>();
        let entries = state.by_project.entry(key).or_default();
        if entries.iter().any(|known| known == &stored) {
            false
        } else {
            entries.push(stored);
            true
        }
    };
    if added {
        mark_dirty(project.to_owned(), cx);
        announce(project, cx);
    }
    added
}

/// Replaces watch expression at `index`. An empty replacement removes the watch.
pub(super) fn edit(project: &str, index: usize, expression: String, cx: &mut App) -> bool {
    if project.is_empty() {
        return false;
    }
    let Some(stored) = normalize_expression(&expression) else {
        return remove(project, index, cx);
    };
    let key = path_key(project);
    let changed = {
        let state = cx.default_global::<State>();
        let Some(entries) = state.by_project.get_mut(&key) else {
            return false;
        };
        if index >= entries.len() {
            return false;
        }
        if entries[index] == stored
            || entries
                .iter()
                .enumerate()
                .any(|(i, known)| i != index && known == &stored)
        {
            false
        } else {
            entries[index] = stored;
            true
        }
    };
    if changed {
        mark_dirty(project.to_owned(), cx);
        announce(project, cx);
    }
    changed
}

pub(super) fn remove(project: &str, index: usize, cx: &mut App) -> bool {
    if project.is_empty() {
        return false;
    }
    let key = path_key(project);
    let removed = {
        let state = cx.default_global::<State>();
        let Some(entries) = state.by_project.get_mut(&key) else {
            return false;
        };
        if index >= entries.len() {
            return false;
        }
        entries.remove(index);
        if entries.is_empty() {
            state.by_project.remove(&key);
        }
        true
    };
    if removed {
        mark_dirty(project.to_owned(), cx);
        announce(project, cx);
    }
    removed
}

#[cfg(test)]
pub(super) fn clear(project: &str, cx: &mut App) {
    if project.is_empty() {
        return;
    }
    let key = path_key(project);
    let had = cx
        .default_global::<State>()
        .by_project
        .remove(&key)
        .is_some();
    if had {
        mark_dirty(project.to_owned(), cx);
        announce(project, cx);
    }
}

fn announce(project: &str, cx: &mut App) {
    let hub = ensure_hub(cx);
    let project = project.to_owned();
    hub.update(cx, |_, cx| cx.emit(WatchesChanged { project }));
}

fn parse_json(saved: &Value) -> Vec<String> {
    let mut expressions = Vec::new();
    for item in saved
        .get("expressions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        if let Some(expr) = item.as_str().and_then(normalize_expression)
            && !expressions.iter().any(|known| known == &expr)
        {
            expressions.push(expr);
        }
    }
    expressions
}

fn project_json(project: &str, cx: &App) -> Option<Value> {
    let expressions = list(project, cx);
    (!expressions.is_empty()).then(|| json!({ "version": 1, "expressions": expressions }))
}

fn mark_dirty(project: String, cx: &mut App) {
    cx.default_global::<State>().dirty.insert(project);
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(PERSIST_DELAY).await;
        cx.update(persist);
    });
    cx.default_global::<State>().persist = Some(task);
}

fn persist(cx: &mut App) {
    let dirty = std::mem::take(&mut cx.default_global::<State>().dirty);
    for project in dirty {
        let value = project_json(&project, cx);
        if settings::value(&project, PAGE, cx) == value {
            continue;
        }
        let host = PageHost {
            project,
            page: PAGE,
        };
        code_shell::in_window(cx, |window, cx| host.save(value, window, cx));
    }
}

/// Saves pending watch changes immediately, for tests.
#[cfg(test)]
pub(super) fn persist_now(cx: &mut App) {
    persist(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_expressions_and_ignores_runtime_fields() {
        let multiline = "    sum([\n        1,\n        2,\n    ])";
        let saved = json!({
            "version": 1,
            "expressions": ["  response.data ", "", "len(items)", "response.data", multiline],
            "values": ["should-be-ignored"],
        });
        assert_eq!(
            parse_json(&saved),
            ["response.data", "len(items)", multiline]
        );
    }
}
