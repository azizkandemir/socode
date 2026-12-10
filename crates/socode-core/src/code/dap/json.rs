//! Safe, side-effect-free JSON formatting for DAP evaluation results.
//!
//! A JSON view is offered only when the adapter's result text is itself valid
//! JSON or when an expandable DAP variable tree consists strictly of plain
//! JSON-compatible containers (Python `dict`/`list`/`tuple`, Go string maps,
//! slices and arrays, JavaScript plain `Object` and `Array`) and scalars.
//! Arbitrary objects, class instances, structs, non-string or colliding keys,
//! and lossy large integers are refused rather than turned into misleading JSON.
//! Extra debugger expressions and serialization methods are never run.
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

/// Cheap synchronous check before issuing any DAP `variables` requests.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonAvailability {
    /// Already resolved without touching DAP `variables` (direct JSON or refused).
    Ready(JsonRepresentation),
    /// Eligible plain container whose DAP children should be fetched only when
    /// the user opens the JSON view.
    NeedsFetch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ContainerKind {
    Sequence,
    PythonDict,
    GoStringMap,
    JsPlainObject,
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

/// Checks whether `evaluation` can be formatted as JSON without issuing any DAP
/// `variables` requests.
pub fn json_preview_availability(evaluation: &Evaluation) -> JsonAvailability {
    match try_direct_json(&evaluation.result, !evaluation.is_expandable()) {
        DirectJson::Parsed(value) => {
            let incomplete = looks_truncated(&evaluation.result);
            let note = incomplete.then(|| "Adapter returned a truncated result.".to_owned());
            let repr = match serde_json::to_string_pretty(&value) {
                Ok(text) => JsonRepresentation::Available {
                    text,
                    incomplete,
                    note,
                },
                Err(_) => JsonRepresentation::Unavailable {
                    reason: "Result could not be formatted as JSON.".into(),
                },
            };
            return JsonAvailability::Ready(repr);
        }
        DirectJson::Rejected(reason) => {
            return JsonAvailability::Ready(JsonRepresentation::Unavailable { reason });
        }
        DirectJson::NotJson => {}
    }

    if !evaluation.is_expandable() {
        let reason = if looks_truncated(&evaluation.result) {
            "Result was truncated by the debugger and is not valid JSON."
        } else {
            "Result is not valid JSON."
        };
        return JsonAvailability::Ready(JsonRepresentation::Unavailable {
            reason: reason.into(),
        });
    }

    if evaluation.is_lazy() {
        return JsonAvailability::Ready(JsonRepresentation::Unavailable {
            reason: "Lazy values are not automatically expanded for JSON.".into(),
        });
    }

    if let Err(reason) = classify_container(
        evaluation.type_name.as_deref(),
        &evaluation.result,
        evaluation.presentation_hint.as_ref(),
    ) {
        return JsonAvailability::Ready(JsonRepresentation::Unavailable { reason });
    }

    JsonAvailability::NeedsFetch
}

/// Produces a JSON representation of `evaluation`, reading DAP child variables
/// from `session` only when needed and strictly bounded.
pub fn evaluation_to_json(
    session: Option<&Session>,
    evaluation: &Evaluation,
) -> JsonRepresentation {
    evaluation_to_json_at_epoch(session, session.map(Session::stop_epoch), evaluation)
}

/// Produces a JSON representation of `evaluation`, stopping immediately if
/// `session` leaves `expected_epoch` or resumes while walking child variables.
pub fn evaluation_to_json_at_epoch(
    session: Option<&Session>,
    expected_epoch: Option<u64>,
    evaluation: &Evaluation,
) -> JsonRepresentation {
    if let JsonAvailability::Ready(repr) = json_preview_availability(evaluation) {
        return repr;
    }

    let kind = match classify_container(
        evaluation.type_name.as_deref(),
        &evaluation.result,
        evaluation.presentation_hint.as_ref(),
    ) {
        Ok(kind) => kind,
        Err(reason) => return JsonRepresentation::Unavailable { reason },
    };

    let Some(session) = session else {
        return JsonRepresentation::Unavailable {
            reason: "Variable reference has expired.".into(),
        };
    };

    let mut state = BuildState {
        nodes: 0,
        ancestors: HashSet::new(),
        notes: Vec::new(),
        expected_epoch,
    };
    match build_container(
        session,
        evaluation.variables_reference,
        kind,
        evaluation.indexed_children,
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
    expected_epoch: Option<u64>,
}

impl BuildState {
    fn add_note(&mut self, note: impl Into<String>) {
        let note = note.into();
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    fn check_live(&self, session: &Session) -> Result<(), String> {
        if let Some(expected) = self.expected_epoch {
            if session.state().stop().is_none() || session.stop_epoch() != expected {
                return Err("Result expired because the program resumed or stepped.".into());
            }
        }
        Ok(())
    }
}

enum DirectJson {
    Parsed(Value),
    Rejected(String),
    NotJson,
}

/// Parses `result` when it is already valid JSON text (or a quoted string
/// holding a valid JSON object or array, as with HTTP response bodies).
fn try_direct_json(result: &str, allow_scalars: bool) -> DirectJson {
    let trimmed = result.trim();
    if trimmed.is_empty() {
        return DirectJson::NotJson;
    }
    if is_integer_text(trimmed) {
        if !allow_scalars {
            return DirectJson::NotJson;
        }
        return match parse_exact_integer(trimmed) {
            Some(value) => DirectJson::Parsed(value),
            None => DirectJson::Rejected(
                "Integer value exceeds 64-bit JSON precision and cannot be represented losslessly."
                    .into(),
            ),
        };
    }
    if let Ok(value) = serde_json::from_str::<Value>(trimmed) {
        match &value {
            Value::Object(_) | Value::Array(_) => {
                if has_lossy_integer_token(trimmed) {
                    return DirectJson::Rejected(
                        "Contains an integer exceeding 64-bit precision that would lose accuracy in JSON."
                            .into(),
                    );
                }
                return DirectJson::Parsed(value);
            }
            Value::String(inner) => {
                match parse_json_container(inner) {
                    DirectJson::NotJson => {}
                    other => return other,
                }
                if allow_scalars {
                    return DirectJson::Parsed(value);
                }
            }
            _ if allow_scalars => {
                if has_lossy_integer_token(trimmed) {
                    return DirectJson::Rejected(
                        "Integer value exceeds 64-bit JSON precision and cannot be represented losslessly."
                            .into(),
                    );
                }
                return DirectJson::Parsed(value);
            }
            _ => {}
        }
    }
    // Single-quoted Python/JS string whose contents are a strict JSON object/array.
    if let Some(unquoted) = unquote_single(trimmed) {
        match parse_json_container(&unquoted) {
            DirectJson::NotJson => {}
            other => return other,
        }
    }
    DirectJson::NotJson
}

fn parse_json_container(text: &str) -> DirectJson {
    let trimmed = text.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return DirectJson::NotJson;
    }
    match serde_json::from_str::<Value>(trimmed) {
        Ok(value @ (Value::Object(_) | Value::Array(_))) => {
            if has_lossy_integer_token(trimmed) {
                DirectJson::Rejected(
                    "Contains an integer exceeding 64-bit precision that would lose accuracy in JSON."
                        .into(),
                )
            } else {
                DirectJson::Parsed(value)
            }
        }
        _ => DirectJson::NotJson,
    }
}

/// Scans valid JSON text for integer tokens outside strings that would overflow
/// `i64`/`u64` and silently degrade into lossy `f64` values in `serde_json`.
fn has_lossy_integer_token(text: &str) -> bool {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i += 2;
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
            }
            b'-' | b'0'..=b'9' => {
                let start = i;
                if bytes[i] == b'-' {
                    i += 1;
                }
                let mut is_float = false;
                while i < bytes.len() {
                    match bytes[i] {
                        b'0'..=b'9' => i += 1,
                        b'.' | b'e' | b'E' | b'+' | b'-' => {
                            is_float = true;
                            i += 1;
                        }
                        _ => break,
                    }
                }
                let token = &text[start..i];
                if !is_float && is_integer_text(token) && parse_exact_integer(token).is_none() {
                    return true;
                }
            }
            _ => i += 1,
        }
    }
    false
}

fn is_go_array_type(trimmed: &str) -> bool {
    let Some(rest) = trimmed.strip_prefix('[') else {
        return false;
    };
    let Some((len_part, elem_part)) = rest.split_once(']') else {
        return false;
    };
    !len_part.is_empty() && len_part.bytes().all(|b| b.is_ascii_digit()) && !elem_part.is_empty()
}

/// Strictly allowlists only known plain JSON-compatible container types:
/// Python `dict`, `list`, `tuple`; Go `map[string]...`, slices and arrays;
/// JavaScript plain `Object` and `Array`. Every other expandable type is
/// refused so arbitrary objects, structs or class instances are never fabricated
/// into misleading JSON.
fn classify_container(
    type_name: Option<&str>,
    result: &str,
    hint: Option<&PresentationHint>,
) -> Result<ContainerKind, String> {
    if let Some(hint) = hint {
        if matches!(
            hint.kind.as_deref(),
            Some(
                "method" | "class" | "event" | "interface" | "virtual" | "baseClass" | "innerClass"
            )
        ) {
            return Err("Only plain JSON containers and scalars can be shown as JSON.".into());
        }
    }
    let Some(raw_type) = type_name.map(str::trim).filter(|kind| !kind.is_empty()) else {
        return Err("Object type is unknown and cannot be safely represented as JSON.".into());
    };
    let lower = raw_type.to_ascii_lowercase();
    let preview = result.trim();

    // Python plain containers.
    if lower == "dict" {
        return Ok(ContainerKind::PythonDict);
    }
    if lower == "list" || lower == "tuple" {
        return Ok(ContainerKind::Sequence);
    }

    // Go slices, fixed-length arrays, and maps.
    if raw_type.starts_with("[]") || is_go_array_type(raw_type) {
        return Ok(ContainerKind::Sequence);
    }
    if raw_type.starts_with("map[") {
        if raw_type.starts_with("map[string]") {
            return Ok(ContainerKind::GoStringMap);
        }
        return Err(format!(
            "Map type \"{raw_type}\" has non-string keys and cannot be represented as JSON."
        ));
    }

    // JavaScript Array and plain Object (rejecting class instances like `Point {x: 1}`).
    if lower == "array" || lower.starts_with("array(") {
        return Ok(ContainerKind::Sequence);
    }
    if lower == "object" {
        if preview == "Array" || preview.starts_with("Array(") || preview.starts_with('[') {
            return Ok(ContainerKind::Sequence);
        }
        if preview == "Object" || preview.starts_with('{') || preview.starts_with("Object {") {
            return Ok(ContainerKind::JsPlainObject);
        }
        return Err(format!(
            "Instance \"{}\" is not a plain JSON object.",
            preview_head(preview)
        ));
    }

    Err(format!(
        "Type \"{raw_type}\" is not a plain JSON container."
    ))
}

fn preview_head(text: &str) -> String {
    let mut out: String = text.chars().take(40).collect();
    if out.len() < text.len() {
        out.push('…');
    }
    out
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

fn object_key(name: &str, kind: ContainerKind) -> Result<String, String> {
    match kind {
        ContainerKind::PythonDict => {
            if let Some(unquoted) = unquote_single(name) {
                return Ok(unquoted);
            }
            if let Ok(Value::String(unquoted)) = serde_json::from_str::<Value>(name) {
                return Ok(unquoted);
            }
            Err(format!(
                "Non-string key \"{name}\" cannot be represented as JSON."
            ))
        }
        ContainerKind::GoStringMap => {
            if let Ok(Value::String(unquoted)) = serde_json::from_str::<Value>(name) {
                return Ok(unquoted);
            }
            if let Some(unquoted) = unquote_single(name) {
                return Ok(unquoted);
            }
            Ok(name.to_owned())
        }
        ContainerKind::JsPlainObject => {
            if name.starts_with("Symbol(") {
                return Err(format!(
                    "Non-string key \"{name}\" cannot be represented as JSON."
                ));
            }
            Ok(name.to_owned())
        }
        ContainerKind::Sequence => unreachable!(),
    }
}

fn build_container(
    session: &Session,
    reference: i64,
    kind: ContainerKind,
    indexed: Option<u64>,
    depth: usize,
    state: &mut BuildState,
) -> Result<Value, String> {
    state.check_live(session)?;
    if depth >= MAX_DEPTH {
        return Err(format!(
            "Result exceeds maximum JSON nesting depth ({MAX_DEPTH})."
        ));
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
    if let Err(error) = state.check_live(session) {
        state.ancestors.remove(&reference);
        return Err(error);
    }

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

    let result = match kind {
        ContainerKind::Sequence => {
            let mut array = Vec::new();
            for child in real {
                // js-debug lists `length` alongside indexed array elements.
                if child.name == "length" && child.variables_reference == 0 {
                    continue;
                }
                if state.nodes >= MAX_NODES {
                    state.ancestors.remove(&reference);
                    return Err(format!(
                        "Result exceeds maximum JSON size ({MAX_NODES} values)."
                    ));
                }
                state.nodes += 1;
                array.push(convert_variable(session, child, depth + 1, state)?);
            }
            Ok(Value::Array(array))
        }
        ContainerKind::PythonDict | ContainerKind::GoStringMap | ContainerKind::JsPlainObject => {
            let mut object = Map::new();
            for child in real {
                if state.nodes >= MAX_NODES {
                    state.ancestors.remove(&reference);
                    return Err(format!(
                        "Result exceeds maximum JSON size ({MAX_NODES} values)."
                    ));
                }
                state.nodes += 1;
                let key = object_key(&child.name, kind)?;
                if object.contains_key(&key) {
                    state.ancestors.remove(&reference);
                    return Err(format!(
                        "Duplicate or colliding key \"{key}\" cannot be represented losslessly as JSON."
                    ));
                }
                let value = convert_variable(session, child, depth + 1, state)?;
                object.insert(key, value);
            }
            Ok(Value::Object(object))
        }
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
    state.check_live(session)?;
    if variable.variables_reference > 0 {
        if variable
            .presentation_hint
            .as_ref()
            .is_some_and(|hint| hint.lazy)
        {
            return Err("Contains a lazy property that is not expanded for JSON.".into());
        }
        let kind = classify_container(
            variable.type_name.as_deref(),
            &variable.value,
            variable.presentation_hint.as_ref(),
        )?;
        return build_container(
            session,
            variable.variables_reference,
            kind,
            variable.indexed_children,
            depth,
            state,
        );
    }

    match parse_plain_scalar(&variable.value, variable.type_name.as_deref()) {
        Ok(value) => {
            if looks_truncated(&variable.value) {
                state.add_note("One or more values were truncated by the debugger.");
            }
            Ok(value)
        }
        Err(reason) => Err(format!("Value for \"{}\": {reason}", variable.name)),
    }
}

fn is_integer_text(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn parse_exact_integer(text: &str) -> Option<Value> {
    if let Ok(i) = text.parse::<i64>() {
        return Some(Value::Number(Number::from(i)));
    }
    if let Ok(u) = text.parse::<u64>() {
        return Some(Value::Number(Number::from(u)));
    }
    None
}

fn parse_plain_scalar(value: &str, type_name: Option<&str>) -> Result<Value, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("empty value cannot be represented as JSON.".into());
    }
    let kind = type_name.map(|t| t.trim().to_ascii_lowercase());
    match trimmed {
        "true" | "True" => return Ok(Value::Bool(true)),
        "false" | "False" => return Ok(Value::Bool(false)),
        "null" | "None" | "nil" => return Ok(Value::Null),
        "undefined" | "NaN" | "Infinity" | "-Infinity" | "nan" | "inf" | "-inf" => {
            return Err(format!("\"{trimmed}\" is not valid JSON."));
        }
        _ => {}
    }

    // Exact integers: never degrade values outside i64/u64 into lossy floats.
    if is_integer_text(trimmed) {
        return parse_exact_integer(trimmed).ok_or_else(|| {
            "integer exceeds 64-bit precision and cannot be represented losslessly as JSON.".into()
        });
    }

    // Valid JSON literal (double-quoted string or finite float).
    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        return match parsed {
            Value::String(_) | Value::Number(_) | Value::Bool(_) | Value::Null => Ok(parsed),
            Value::Array(items) if items.is_empty() => Ok(Value::Array(items)),
            Value::Object(map) if map.is_empty() => Ok(Value::Object(map)),
            _ => Err("cannot be safely represented as JSON.".into()),
        };
    }

    // Single-quoted Python/JS string.
    if let Some(unquoted) = unquote_single(trimmed) {
        return Ok(Value::String(unquoted));
    }

    // Empty Python/Go/JS containers without a variablesReference.
    if trimmed == "{}" {
        return Ok(Value::Object(Map::new()));
    }
    if trimmed == "[]" || (trimmed == "()" && kind.as_deref() == Some("tuple")) {
        return Ok(Value::Array(Vec::new()));
    }

    // Finite float fallback for typed floats only (never integers).
    if kind
        .as_deref()
        .is_some_and(|k| matches!(k, "float" | "float32" | "float64" | "number"))
    {
        if let Ok(f) = trimmed.parse::<f64>() {
            if f.is_finite() {
                if let Some(num) = Number::from_f64(f) {
                    return Ok(Value::Number(num));
                }
            }
        }
    }

    Err("cannot be safely represented as JSON.".into())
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
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    };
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

    fn open_session(
        script: impl FnOnce(&mut crate::code::dap::fake::Peer) + Send + 'static,
    ) -> (Arc<Session>, std::thread::JoinHandle<()>) {
        let (client, incoming, adapter) = fake(script);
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
        (session, adapter)
    }

    #[test]
    fn direct_json_non_json_and_large_integers() {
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

        // Integers above 2^64 (both direct and inside JSON text) are refused, never emitted as floats.
        let huge_int = leaf_eval("18446744073709551616", Some("int"));
        assert!(matches!(
            evaluation_to_json(None, &huge_int),
            JsonRepresentation::Unavailable { reason } if reason.contains("64-bit")
        ));
        let huge_in_json = leaf_eval(r#"{"id": 18446744073709551616}"#, Some("str"));
        assert!(matches!(
            evaluation_to_json(None, &huge_in_json),
            JsonRepresentation::Unavailable { reason } if reason.contains("64-bit")
        ));
    }

    #[test]
    fn allowlists_plain_containers_and_rejects_instances_bad_keys_limits_and_lossy_ints() {
        let (session, adapter) = open_session(|peer| {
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
                        "py_point" => peer.respond(
                            &message,
                            json!({
                                "result": "Point(x=1, y=2)",
                                "type": "Point",
                                "variablesReference": 510,
                            }),
                        ),
                        "go_point" => peer.respond(
                            &message,
                            json!({
                                "result": "main.Point {x: 1, y: 2}",
                                "type": "main.Point",
                                "variablesReference": 510,
                            }),
                        ),
                        "js_point" => peer.respond(
                            &message,
                            json!({
                                "result": "Point {x: 1, y: 2}",
                                "type": "object",
                                "variablesReference": 510,
                            }),
                        ),
                        "js_plain" => peer.respond(
                            &message,
                            json!({
                                "result": "{x: 1, y: 2}",
                                "type": "Object",
                                "variablesReference": 511,
                            }),
                        ),
                        "non_string_key" => peer.respond(
                            &message,
                            json!({
                                "result": "{1: 'a'}",
                                "type": "dict",
                                "variablesReference": 512,
                            }),
                        ),
                        "colliding_keys" => peer.respond(
                            &message,
                            json!({
                                "result": "{'1': 'a', \"1\": 'b'}",
                                "type": "dict",
                                "variablesReference": 513,
                            }),
                        ),
                        "huge_int_dict" => peer.respond(
                            &message,
                            json!({
                                "result": "{'n': 18446744073709551616}",
                                "type": "dict",
                                "variablesReference": 514,
                            }),
                        ),
                        "deep_dict" => peer.respond(
                            &message,
                            json!({
                                "result": "{'next': ...}",
                                "type": "dict",
                                "variablesReference": 600,
                            }),
                        ),
                        "huge_nodes" => peer.respond(
                            &message,
                            json!({
                                "result": "[[...], ...]",
                                "type": "list",
                                "variablesReference": 700,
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
                        _ => peer
                            .respond(&message, json!({ "result": "0", "variablesReference": 0 })),
                    },
                    "variables" => {
                        let reference = arguments["variablesReference"].as_i64().unwrap();
                        match reference {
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
                            510 => peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "x", "value": "1", "type": "int", "variablesReference": 0 },
                                    { "name": "y", "value": "2", "type": "int", "variablesReference": 0 },
                                ] }),
                            ),
                            511 => peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "x", "value": "1", "type": "number", "variablesReference": 0 },
                                    { "name": "y", "value": "2", "type": "number", "variablesReference": 0 },
                                    { "name": "[[Prototype]]", "value": "Object", "variablesReference": 999 },
                                ] }),
                            ),
                            512 => peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "1", "value": "'a'", "type": "str", "variablesReference": 0 },
                                    { "name": "'1'", "value": "'b'", "type": "str", "variablesReference": 0 },
                                ] }),
                            ),
                            513 => peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "'1'", "value": "'a'", "type": "str", "variablesReference": 0 },
                                    { "name": "\"1\"", "value": "'b'", "type": "str", "variablesReference": 0 },
                                ] }),
                            ),
                            514 => peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "'n'", "value": "18446744073709551616", "type": "int", "variablesReference": 0 },
                                ] }),
                            ),
                            600..=620 => peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "'next'", "value": "{}", "type": "dict", "variablesReference": reference + 1 },
                                ] }),
                            ),
                            700 => {
                                // 20 child lists x 60 ints = 1200 nodes (> MAX_NODES = 1000).
                                let lists: Vec<Value> = (0..20)
                                    .map(|i| json!({ "name": i.to_string(), "value": "[...]", "type": "list", "variablesReference": 701 + i }))
                                    .collect();
                                peer.respond(&message, json!({ "variables": lists }));
                            }
                            701..=720 => {
                                let nums: Vec<Value> = (0..60)
                                    .map(|i| json!({ "name": i.to_string(), "value": i.to_string(), "type": "int", "variablesReference": 0 }))
                                    .collect();
                                peer.respond(&message, json!({ "variables": nums }));
                            }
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
                        }
                    }
                    "disconnect" => {
                        peer.respond(&message, json!({}));
                        break;
                    }
                    _ => peer.respond(&message, json!({})),
                }
            }
        });

        // Plain Python dict and plain JS Object succeed.
        let data = session
            .evaluate("data", Some(100), EvaluateContext::Watch)
            .unwrap();
        match evaluation_to_json(Some(&session), &data) {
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
        let js_plain = session
            .evaluate("js_plain", Some(100), EvaluateContext::Watch)
            .unwrap();
        match evaluation_to_json(Some(&session), &js_plain) {
            JsonRepresentation::Available { text, .. } => {
                let parsed: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(parsed, json!({ "x": 1, "y": 2 }));
            }
            other => panic!("expected JSON for plain JS Object, got {other:?}"),
        }

        // Expandable class instances & structs (Python, Go, JS) are refused.
        for expr in ["py_point", "go_point", "js_point", "fn_obj"] {
            let eval = session
                .evaluate(expr, Some(100), EvaluateContext::Watch)
                .unwrap();
            assert!(
                matches!(
                    evaluation_to_json(Some(&session), &eval),
                    JsonRepresentation::Unavailable { .. }
                ),
                "{expr} must not be turned into JSON"
            );
        }

        // Non-string keys and colliding keys are refused instead of silently overwriting.
        let non_string = session
            .evaluate("non_string_key", Some(100), EvaluateContext::Watch)
            .unwrap();
        assert!(matches!(
            evaluation_to_json(Some(&session), &non_string),
            JsonRepresentation::Unavailable { reason } if reason.contains("Non-string key")
        ));
        let colliding = session
            .evaluate("colliding_keys", Some(100), EvaluateContext::Watch)
            .unwrap();
        assert!(matches!(
            evaluation_to_json(Some(&session), &colliding),
            JsonRepresentation::Unavailable { reason } if reason.contains("Duplicate")
        ));

        // Large integer (> 2^64) inside a container is refused rather than emitted as a lossy float.
        let huge_int = session
            .evaluate("huge_int_dict", Some(100), EvaluateContext::Watch)
            .unwrap();
        assert!(matches!(
            evaluation_to_json(Some(&session), &huge_int),
            JsonRepresentation::Unavailable { reason } if reason.contains("64-bit")
        ));

        // Depth limit and node limit make JSON unavailable rather than emitting null.
        let deep = session
            .evaluate("deep_dict", Some(100), EvaluateContext::Watch)
            .unwrap();
        assert!(matches!(
            evaluation_to_json(Some(&session), &deep),
            JsonRepresentation::Unavailable { reason } if reason.contains("nesting depth")
        ));
        let huge = session
            .evaluate("huge_nodes", Some(100), EvaluateContext::Watch)
            .unwrap();
        assert!(matches!(
            evaluation_to_json(Some(&session), &huge),
            JsonRepresentation::Unavailable { reason } if reason.contains("maximum JSON size")
        ));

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

        drop(session);
        adapter.join().unwrap();
    }

    #[test]
    fn json_walk_stops_when_program_steps_mid_walk() {
        let child_asked = Arc::new(AtomicBool::new(false));
        let child_asked_script = child_asked.clone();
        let (session, adapter) = open_session(move |peer| {
            let mut launch = None;
            let mut line = 1;
            while let Some(message) = peer.next() {
                if message["type"] != json!("request") {
                    continue;
                }
                let arguments = &message["arguments"];
                match message["command"].as_str().unwrap() {
                    "initialize" => peer.respond(
                        &message,
                        json!({ "supportsConfigurationDoneRequest": true }),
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
                            "id": 100 + line, "name": "f", "line": line, "column": 1,
                            "source": { "path": "/p/app.py" }
                        }] }),
                    ),
                    "evaluate" => peer.respond(
                        &message,
                        json!({
                            "result": "{'nested': {'x': 1}}",
                            "type": "dict",
                            "variablesReference": 800,
                        }),
                    ),
                    "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                        800 => {
                            // Program steps to a new stop while the first variables response returns.
                            line += 1;
                            peer.event("continued", json!({ "threadId": 1 }));
                            peer.event("stopped", json!({ "reason": "step", "threadId": 1 }));
                            peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "'nested'", "value": "{'x': 1}", "type": "dict", "variablesReference": 801 },
                                ] }),
                            );
                        }
                        801 => {
                            child_asked_script.store(true, Ordering::SeqCst);
                            peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "'x'", "value": "1", "type": "int", "variablesReference": 0 },
                                ] }),
                            );
                        }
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

        let eval = session
            .evaluate("nested", Some(101), EvaluateContext::Watch)
            .unwrap();
        let epoch = session.stop_epoch();
        let repr = evaluation_to_json_at_epoch(Some(&session), Some(epoch), &eval);
        assert!(
            matches!(repr, JsonRepresentation::Unavailable { ref reason } if reason.contains("expired")),
            "expected expired walk refusal, got {repr:?}"
        );
        assert!(
            !child_asked.load(Ordering::SeqCst),
            "walk must stop before sending old references to a new stop"
        );

        drop(session);
        adapter.join().unwrap();
    }
}
