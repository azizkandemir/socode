//! Safe, side-effect-free JSON formatting for DAP evaluation results.
//!
//! A JSON view is offered only when the adapter's result text is itself valid
//! JSON or when an expandable DAP variable tree contains plain JSON-compatible
//! data. Extra debugger expressions and serialization methods are never run.
use super::session::Session;
use super::types::{Evaluation, Page, PresentationHint, Variable};
use serde_json::{Map, Number, Value};
use std::collections::HashSet;

const MAX_DEPTH: usize = 16;
const MAX_NODES: usize = 1000;
const MAX_CHILDREN: u64 = 200;

/// Result of attempting to represent a DAP evaluation as pretty-printed JSON.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonRepresentation {
    Available {
        text: String,
        incomplete: bool,
        note: Option<String>,
    },
    Unavailable {
        reason: String,
    },
}

impl JsonRepresentation {
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available { .. })
    }

    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Available { text, .. } => Some(text),
            Self::Unavailable { .. } => None,
        }
    }
}

/// Best-effort check for whether an adapter shortened its result preview text.
pub fn looks_truncated(result: &str) -> bool {
    let trimmed = result.trim();
    if trimmed.is_empty() {
        return false;
    }
    if trimmed.contains("... (+")
        || trimmed.ends_with("...)")
        || trimmed.ends_with(", ...]")
        || trimmed.ends_with(", ...}")
        || trimmed.ends_with("...]")
        || trimmed.ends_with("...}")
        || trimmed.ends_with('…')
    {
        return true;
    }
    if trimmed.ends_with("...") {
        let unclosed_double =
            trimmed.starts_with('"') && (trimmed.len() == 3 || !trimmed[1..].ends_with('"'));
        let unclosed_single =
            trimmed.starts_with('\'') && (trimmed.len() == 3 || !trimmed[1..].ends_with('\''));
        if unclosed_double || unclosed_single || trimmed.len() > 20 {
            return true;
        }
    }
    false
}

/// Produces a JSON representation of `evaluation`, reading DAP child variables
/// from `session` only when needed and strictly bounded.
pub fn evaluation_to_json(
    session: Option<&Session>,
    evaluation: &Evaluation,
) -> JsonRepresentation {
    if let Some(value) = direct_json(&evaluation.result, !evaluation.is_expandable()) {
        let incomplete = looks_truncated(&evaluation.result);
        let note = incomplete.then(|| "Adapter returned a truncated result.".to_owned());
        return match serde_json::to_string_pretty(&value) {
            Ok(text) => JsonRepresentation::Available {
                text,
                incomplete,
                note,
            },
            Err(_) => JsonRepresentation::Unavailable {
                reason: "Result could not be formatted as JSON.".into(),
            },
        };
    }

    if !evaluation.is_expandable() {
        let reason = if looks_truncated(&evaluation.result) {
            "Result was truncated by the debugger and is not valid JSON."
        } else {
            "Result is not valid JSON."
        };
        return JsonRepresentation::Unavailable {
            reason: reason.into(),
        };
    }

    if evaluation.is_lazy() {
        return JsonRepresentation::Unavailable {
            reason: "Lazy values are not automatically expanded for JSON.".into(),
        };
    }

    if let Some(reason) = non_plain_reason(
        evaluation.type_name.as_deref(),
        &evaluation.result,
        evaluation.presentation_hint.as_ref(),
    ) {
        return JsonRepresentation::Unavailable { reason };
    }

    let Some(session) = session else {
        return JsonRepresentation::Unavailable {
            reason: "Variable reference has expired.".into(),
        };
    };

    let mut state = BuildState {
        nodes: 0,
        ancestors: HashSet::new(),
        notes: Vec::new(),
    };
    match build_container(
        session,
        evaluation.variables_reference,
        evaluation.type_name.as_deref(),
        evaluation.indexed_children,
        evaluation.named_children,
        0,
        &mut state,
    ) {
        Ok(value) => match serde_json::to_string_pretty(&value) {
            Ok(text) => {
                let incomplete = !state.notes.is_empty();
                let note = incomplete.then(|| state.notes.join(" "));
                JsonRepresentation::Available {
                    text,
                    incomplete,
                    note,
                }
            }
            Err(_) => JsonRepresentation::Unavailable {
                reason: "Result could not be formatted as JSON.".into(),
            },
        },
        Err(reason) => JsonRepresentation::Unavailable { reason },
    }
}

struct BuildState {
    nodes: usize,
    ancestors: HashSet<i64>,
    notes: Vec<String>,
}

impl BuildState {
    fn add_note(&mut self, note: impl Into<String>) {
        let note = note.into();
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }
}

/// Parses `result` when it is already valid JSON text (or a quoted string
/// holding a valid JSON object or array, as with HTTP response bodies).
fn direct_json(result: &str, allow_scalars: bool) -> Option<Value> {
    let trimmed = result.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        match &value {
            Value::Object(_) | Value::Array(_) => return Some(value),
            Value::String(inner) => {
                if let Some(parsed) = parse_json_container(inner) {
                    return Some(parsed);
                }
                if allow_scalars {
                    return Some(value);
                }
            }
            _ if allow_scalars => return Some(value),
            _ => {}
        }
    }
    // Single-quoted Python/JS string whose contents are strict JSON object/array.
    if let Some(unquoted) = unquote_single(trimmed) {
        if let Some(parsed) = parse_json_container(&unquoted) {
            return Some(parsed);
        }
    }
    None
}

fn parse_json_container(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return None;
    }
    match serde_json::from_str::<Value>(trimmed).ok()? {
        value @ (Value::Object(_) | Value::Array(_)) => Some(value),
        _ => None,
    }
}

fn non_plain_reason(
    type_name: Option<&str>,
    result: &str,
    hint: Option<&PresentationHint>,
) -> Option<String> {
    if let Some(hint) = hint {
        if matches!(
            hint.kind.as_deref(),
            Some("method" | "class" | "event" | "interface" | "virtual")
        ) {
            return Some("Value is not plain JSON data.".into());
        }
    }
    let trimmed = result.trim();
    if trimmed.starts_with("<function ")
        || trimmed.starts_with("<built-in function")
        || trimmed.starts_with("<bound method")
        || trimmed.starts_with("<module ")
        || trimmed.starts_with("<class ")
        || trimmed.starts_with("[Function")
        || trimmed.starts_with("function ")
        || trimmed.starts_with("async function ")
        || trimmed.starts_with("class ")
        || trimmed.starts_with("func(")
    {
        return Some("Callable, module or class values cannot be represented as JSON.".into());
    }
    let kind = type_name?.trim().to_ascii_lowercase();
    let base = kind.split(['[', '(', '<']).next().unwrap_or(&kind).trim();
    let rejected = matches!(
        base,
        "function"
            | "method"
            | "builtin_function_or_method"
            | "method_descriptor"
            | "wrapper_descriptor"
            | "generator"
            | "coroutine"
            | "async_generator"
            | "module"
            | "type"
            | "class"
            | "code"
            | "frame"
            | "traceback"
            | "socket"
            | "textiowrapper"
            | "bufferedreader"
            | "bufferedwriter"
            | "fileio"
            | "promise"
            | "symbol"
            | "regexp"
            | "weakmap"
            | "weakset"
            | "error"
            | "chan"
            | "func"
            | "unsafe.pointer"
    ) || base.starts_with("func(")
        || base.starts_with("chan ");
    if rejected {
        return Some(format!(
            "Type \"{}\" cannot be safely represented as JSON.",
            type_name.unwrap_or_default()
        ));
    }
    None
}

fn is_synthetic_child(variable: &Variable) -> bool {
    if let Some(hint) = &variable.presentation_hint {
        if matches!(
            hint.kind.as_deref(),
            Some("virtual" | "method" | "class" | "baseClass" | "innerClass" | "interface")
        ) {
            return true;
        }
    }
    let name = variable.name.as_str();
    (name.starts_with("[[") && name.ends_with("]]"))
        || matches!(
            name,
            "__proto__" | "special variables" | "function variables" | "class variables" | "len()"
        )
}

fn looks_like_sequence_type(type_name: Option<&str>) -> bool {
    let Some(kind) = type_name else {
        return false;
    };
    let lower = kind.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "list" | "tuple" | "array" | "slice")
        || lower.starts_with("[]")
        || (lower.starts_with('[') && lower.contains(']'))
        || lower.starts_with("array(")
}

fn is_known_plain_object_type(type_name: Option<&str>) -> bool {
    let Some(kind) = type_name else {
        return false;
    };
    let lower = kind.trim().to_ascii_lowercase();
    matches!(lower.as_str(), "dict" | "object" | "mapping") || lower.starts_with("map[")
}

fn is_sequence(
    type_name: Option<&str>,
    indexed: Option<u64>,
    named: Option<u64>,
    children: &[&Variable],
) -> bool {
    if indexed.is_some_and(|count| count > 0) && named.unwrap_or(0) == 0 {
        return true;
    }
    if looks_like_sequence_type(type_name) {
        return true;
    }
    if children.is_empty() {
        return false;
    }
    children
        .iter()
        .enumerate()
        .all(|(index, child)| child.name == index.to_string())
}

fn build_container(
    session: &Session,
    reference: i64,
    type_name: Option<&str>,
    indexed: Option<u64>,
    named: Option<u64>,
    depth: usize,
    state: &mut BuildState,
) -> Result<Value, String> {
    if depth >= MAX_DEPTH {
        state.add_note(format!("Truncated at maximum nesting depth ({MAX_DEPTH})."));
        return Ok(Value::Null);
    }
    if !state.ancestors.insert(reference) {
        return Err("Contains a circular reference and cannot be represented as JSON.".into());
    }

    let page = indexed.filter(|count| *count > MAX_CHILDREN).map(|count| {
        state.add_note(format!(
            "Truncated to the first {MAX_CHILDREN} of {count} items."
        ));
        Page {
            start: 0,
            count: MAX_CHILDREN,
        }
    });
    let fetched = session
        .variables(reference, page)
        .map_err(|error| error.to_string());
    let fetched = match fetched {
        Ok(list) => list,
        Err(error) => {
            state.ancestors.remove(&reference);
            return Err(error);
        }
    };

    let mut real: Vec<&Variable> = fetched
        .iter()
        .filter(|child| !is_synthetic_child(child))
        .collect();

    if real.len() as u64 > MAX_CHILDREN {
        state.add_note(format!(
            "Truncated to the first {MAX_CHILDREN} of {} entries.",
            real.len()
        ));
        real.truncate(MAX_CHILDREN as usize);
    }

    let sequence = is_sequence(type_name, indexed, named, &real);
    if real.is_empty() && !sequence && !is_known_plain_object_type(type_name) {
        state.ancestors.remove(&reference);
        return Err("Value is not plain JSON data.".into());
    }
    let result = if sequence {
        let mut array = Vec::new();
        for child in real {
            // js-debug lists `length` alongside indexed array elements.
            if child.name == "length" && child.variables_reference == 0 {
                continue;
            }
            if state.nodes >= MAX_NODES {
                state.add_note(format!("Truncated after {MAX_NODES} values."));
                break;
            }
            state.nodes += 1;
            array.push(convert_variable(session, child, depth + 1, state)?);
        }
        Ok(Value::Array(array))
    } else {
        let is_dict = type_name.is_some_and(|kind| {
            let lower = kind.trim().to_ascii_lowercase();
            lower == "dict" || lower.starts_with("map[") || lower == "mapping"
        });
        let mut object = Map::new();
        for child in real {
            if state.nodes >= MAX_NODES {
                state.add_note(format!("Truncated after {MAX_NODES} values."));
                break;
            }
            state.nodes += 1;
            let key = clean_key(&child.name, is_dict);
            let value = convert_variable(session, child, depth + 1, state)?;
            object.insert(key, value);
        }
        Ok(Value::Object(object))
    };

    state.ancestors.remove(&reference);
    result
}

fn convert_variable(
    session: &Session,
    variable: &Variable,
    depth: usize,
    state: &mut BuildState,
) -> Result<Value, String> {
    if variable.variables_reference > 0 {
        if variable
            .presentation_hint
            .as_ref()
            .is_some_and(|hint| hint.lazy)
        {
            return Err("Contains a lazy property that is not expanded for JSON.".into());
        }
        if let Some(reason) = non_plain_reason(
            variable.type_name.as_deref(),
            &variable.value,
            variable.presentation_hint.as_ref(),
        ) {
            return Err(reason);
        }
        if depth >= MAX_DEPTH {
            state.add_note(format!("Truncated at maximum nesting depth ({MAX_DEPTH})."));
            return Ok(Value::Null);
        }
        return build_container(
            session,
            variable.variables_reference,
            variable.type_name.as_deref(),
            variable.indexed_children,
            variable.named_children,
            depth,
            state,
        );
    }

    if let Some(value) = parse_plain_scalar(&variable.value, variable.type_name.as_deref()) {
        if looks_truncated(&variable.value) {
            state.add_note("One or more values were truncated by the debugger.");
        }
        return Ok(value);
    }
    Err(format!(
        "Value for \"{}\" cannot be safely represented as JSON.",
        variable.name
    ))
}

fn clean_key(name: &str, is_dict: bool) -> String {
    if is_dict {
        if let Some(unquoted) = unquote_single(name) {
            return unquoted;
        }
        if let Ok(Value::String(unquoted)) = serde_json::from_str::<Value>(name) {
            return unquoted;
        }
    }
    name.to_owned()
}

fn parse_plain_scalar(value: &str, type_name: Option<&str>) -> Option<Value> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let kind = type_name.map(|t| t.trim().to_ascii_lowercase());
    match trimmed {
        "true" | "True" => return Some(Value::Bool(true)),
        "false" | "False" => return Some(Value::Bool(false)),
        "null" | "None" | "nil" => return Some(Value::Null),
        "undefined" | "NaN" | "Infinity" | "-Infinity" | "nan" | "inf" | "-inf" => return None,
        _ => {}
    }
    // Valid JSON literal (double-quoted string or finite number).
    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        return match parsed {
            Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => Some(parsed),
            // Reject unexpanded collection reprs when variablesReference == 0 unless empty.
            Value::Array(items) if items.is_empty() => Some(Value::Array(items)),
            Value::Object(map) if map.is_empty() => Some(Value::Object(map)),
            _ => None,
        };
    }
    // Single-quoted Python/JS string.
    if let Some(unquoted) = unquote_single(trimmed) {
        return Some(Value::String(unquoted));
    }
    // Empty Python/Go/JS containers without a variablesReference.
    if trimmed == "{}" {
        return Some(Value::Object(Map::new()));
    }
    if trimmed == "[]" || (trimmed == "()" && kind.as_deref() == Some("tuple")) {
        return Some(Value::Array(Vec::new()));
    }
    // Numeric fallback for typed integers/floats (e.g. Go `int` / Python `float`).
    if kind.as_deref().is_some_and(|k| {
        matches!(
            k,
            "int"
                | "int8"
                | "int16"
                | "int32"
                | "int64"
                | "uint"
                | "uint8"
                | "uint16"
                | "uint32"
                | "uint64"
                | "float"
                | "float32"
                | "float64"
                | "number"
        )
    }) {
        if let Ok(i) = trimmed.parse::<i64>() {
            return Some(Value::Number(Number::from(i)));
        }
        if let Ok(f) = trimmed.parse::<f64>() {
            if f.is_finite() {
                if let Some(num) = Number::from_f64(f) {
                    return Some(Value::Number(num));
                }
            }
        }
    }
    None
}

fn unquote_single(text: &str) -> Option<String> {
    let inner = text.strip_prefix('\'')?.strip_suffix('\'')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next()? {
                '\'' => out.push('\''),
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'b' => out.push('\u{0008}'),
                'f' => out.push('\u{000C}'),
                other => {
                    out.push('\\');
                    out.push(other);
                }
            }
        } else if ch == '\'' {
            return None;
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::code::dap::adapter::{Console, DebugRequest, RequestKind, DEBUGPY};
    use crate::code::dap::breakpoints::BreakpointStore;
    use crate::code::dap::fake::fake;
    use crate::code::dap::session::Setup;
    use crate::code::dap::types::{Actor, EvaluateContext};
    use serde_json::json;
    use std::path::PathBuf;
    use std::time::Duration;

    fn leaf_eval(result: &str, type_name: Option<&str>) -> Evaluation {
        Evaluation {
            result: result.into(),
            type_name: type_name.map(Into::into),
            variables_reference: 0,
            named_children: None,
            indexed_children: None,
            presentation_hint: None,
        }
    }

    #[test]
    fn direct_json_and_non_json_leaves() {
        let obj = leaf_eval(r#"{"status":200,"ok":true}"#, Some("str"));
        let formatted = evaluation_to_json(None, &obj);
        assert_eq!(
            formatted,
            JsonRepresentation::Available {
                text: "{\n  \"status\": 200,\n  \"ok\": true\n}".into(),
                incomplete: false,
                note: None,
            }
        );

        // Python single-quoted JSON string unwraps cleanly.
        let py_json = leaf_eval(r#"'{"items": [1, 2]}'"#, Some("str"));
        assert!(matches!(
            evaluation_to_json(None, &py_json),
            JsonRepresentation::Available {
                incomplete: false,
                ..
            }
        ));

        // Arbitrary Python repr is NOT turned into misleading JSON.
        let py_repr = leaf_eval("<Response [200]>", Some("Response"));
        assert!(matches!(
            evaluation_to_json(None, &py_repr),
            JsonRepresentation::Unavailable { .. }
        ));

        // Truncated non-JSON string reports truncation.
        let truncated = leaf_eval("'{\"status\": 200, \"body\": \"abc...", Some("str"));
        assert!(looks_truncated(&truncated.result));
        assert!(matches!(
            evaluation_to_json(None, &truncated),
            JsonRepresentation::Unavailable { reason } if reason.contains("truncated")
        ));
    }

    #[test]
    fn builds_json_from_plain_dap_tree_and_rejects_cycles_and_functions() {
        let (client, incoming, adapter) = fake(|peer| {
            let mut launch = None;
            while let Some(message) = peer.next() {
                if message["type"] != json!("request") {
                    continue;
                }
                let arguments = &message["arguments"];
                match message["command"].as_str().unwrap() {
                    "initialize" => peer.respond(
                        &message,
                        json!({
                            "supportsConfigurationDoneRequest": true,
                            "supportsVariablePaging": true,
                        }),
                    ),
                    "launch" => {
                        launch = Some(message.clone());
                        peer.event("initialized", json!({}));
                    }
                    "setExceptionBreakpoints" => peer.respond(&message, json!({})),
                    "configurationDone" => {
                        peer.respond(&message, json!({}));
                        peer.respond(launch.as_ref().unwrap(), json!({}));
                        peer.event("stopped", json!({ "reason": "breakpoint", "threadId": 1 }));
                    }
                    "threads" => peer.respond(
                        &message,
                        json!({ "threads": [{ "id": 1, "name": "MainThread" }] }),
                    ),
                    "stackTrace" => peer.respond(
                        &message,
                        json!({ "stackFrames": [{
                            "id": 100, "name": "f", "line": 1, "column": 1,
                            "source": { "path": "/p/app.py" }
                        }] }),
                    ),
                    "evaluate" => match arguments["expression"].as_str().unwrap() {
                        "data" => peer.respond(
                            &message,
                            json!({
                                "result": "{'status': 200, 'user': {'id': 42, 'name': 'Ada'}}",
                                "type": "dict",
                                "variablesReference": 500,
                                "namedVariables": 2,
                            }),
                        ),
                        "big_array" => peer.respond(
                            &message,
                            json!({
                                "result": "[0, 1, 2, ...]",
                                "type": "list",
                                "variablesReference": 502,
                                "indexedVariables": 250,
                            }),
                        ),
                        "cyclic" => peer.respond(
                            &message,
                            json!({
                                "result": "{...}",
                                "type": "dict",
                                "variablesReference": 503,
                            }),
                        ),
                        "fn_obj" => peer.respond(
                            &message,
                            json!({
                                "result": "<function work at 0x1>",
                                "type": "function",
                                "variablesReference": 504,
                            }),
                        ),
                        _ => peer.respond(&message, json!({ "result": "0", "variablesReference": 0 })),
                    },
                    "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                        500 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'status'", "value": "200", "type": "int", "variablesReference": 0 },
                                { "name": "'user'", "value": "{'id': 42}", "type": "dict", "variablesReference": 501 },
                                { "name": "special variables", "value": "", "variablesReference": 999 },
                                { "name": "len()", "value": "2", "type": "int", "variablesReference": 0 },
                            ] }),
                        ),
                        501 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'id'", "value": "42", "type": "int", "variablesReference": 0 },
                                { "name": "'name'", "value": "'Ada'", "type": "str", "variablesReference": 0 },
                                { "name": "'active'", "value": "True", "type": "bool", "variablesReference": 0 },
                                { "name": "'extra'", "value": "None", "type": "NoneType", "variablesReference": 0 },
                            ] }),
                        ),
                        502 => {
                            let start = arguments["start"].as_u64().unwrap_or(0);
                            let count = arguments["count"].as_u64().unwrap_or(250);
                            let list: Vec<Value> = (start..(start + count).min(250))
                                .map(|i| json!({ "name": i.to_string(), "value": i.to_string(), "type": "int", "variablesReference": 0 }))
                                .collect();
                            peer.respond(&message, json!({ "variables": list }));
                        }
                        503 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'self'", "value": "{...}", "type": "dict", "variablesReference": 503 },
                            ] }),
                        ),
                        _ => peer.respond(&message, json!({ "variables": [] })),
                    },
                    "disconnect" => {
                        peer.respond(&message, json!({}));
                        break;
                    }
                    _ => peer.respond(&message, json!({})),
                }
            }
        });
        let request = DebugRequest {
            adapter: DEBUGPY,
            kind: RequestKind::Launch,
            label: "app.py".into(),
            cwd: PathBuf::from("/p"),
            arguments: json!({ "program": "app.py", "console": "internalConsole" })
                .as_object()
                .unwrap()
                .clone(),
        };
        let session = Session::open(
            client,
            incoming,
            Setup {
                adapter: super::super::adapter::adapter(DEBUGPY).unwrap(),
                request,
                store: BreakpointStore::new(),
                origin: Actor::User,
                driver: Actor::User,
                parent: None,
                endpoint: None,
            },
        )
        .unwrap();
        let _ = Console::InternalConsole;
        session.wait_for_stop(Duration::from_secs(5)).unwrap();

        let data = session
            .evaluate("data", Some(100), EvaluateContext::Watch)
            .unwrap();
        let json_out = evaluation_to_json(Some(&session), &data);
        match json_out {
            JsonRepresentation::Available {
                text,
                incomplete,
                note,
            } => {
                assert!(!incomplete, "{note:?}");
                let parsed: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(
                    parsed,
                    json!({
                        "status": 200,
                        "user": { "id": 42, "name": "Ada", "active": true, "extra": null }
                    })
                );
            }
            other => panic!("expected JSON, got {other:?}"),
        }

        // Large list is truncated and explicitly marked incomplete.
        let big = session
            .evaluate("big_array", Some(100), EvaluateContext::Watch)
            .unwrap();
        match evaluation_to_json(Some(&session), &big) {
            JsonRepresentation::Available {
                text,
                incomplete,
                note,
            } => {
                assert!(incomplete);
                assert!(note.unwrap_or_default().contains("200"));
                let parsed: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(parsed.as_array().unwrap().len(), 200);
            }
            other => panic!("expected truncated JSON, got {other:?}"),
        }

        // Cyclic reference is refused cleanly.
        let cyclic = session
            .evaluate("cyclic", Some(100), EvaluateContext::Watch)
            .unwrap();
        assert!(matches!(
            evaluation_to_json(Some(&session), &cyclic),
            JsonRepresentation::Unavailable { reason } if reason.contains("circular")
        ));

        // Functions are refused without touching `variables`.
        let func = session
            .evaluate("fn_obj", Some(100), EvaluateContext::Watch)
            .unwrap();
        assert!(matches!(
            evaluation_to_json(Some(&session), &func),
            JsonRepresentation::Unavailable { .. }
        ));

        drop(session);
        adapter.join().unwrap();
    }
}
