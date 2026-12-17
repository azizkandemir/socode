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
use serde::de::DeserializeSeed;
use serde_json::{Map, Number, Value};
use std::collections::HashSet;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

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
    JsArray,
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
            let preview_shorter_than_announced = evaluation.is_expandable()
                && match &value {
                    Value::Array(items) => evaluation
                        .indexed_children
                        .is_some_and(|total| total > items.len() as u64),
                    Value::Object(map) => evaluation
                        .named_children
                        .into_iter()
                        .chain(evaluation.indexed_children)
                        .max()
                        .is_some_and(|total| total > map.len() as u64),
                    _ => false,
                };
            if !preview_shorter_than_announced {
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
#[cfg(test)]
pub(crate) fn evaluation_to_json(
    session: Option<&Session>,
    evaluation: &Evaluation,
) -> JsonRepresentation {
    evaluation_to_json_at_epoch(session, session.map(Session::stop_epoch), None, evaluation)
}

/// Produces a JSON representation of `evaluation`, stopping immediately if
/// `session` leaves `expected_epoch`, resumes, or `cancel` is set while
/// walking child variables.
pub fn evaluation_to_json_at_epoch(
    session: Option<&Session>,
    expected_epoch: Option<u64>,
    cancel: Option<Arc<AtomicBool>>,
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
        cancel,
    };
    match build_container(
        session,
        evaluation.variables_reference,
        kind,
        evaluation.named_children,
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
    cancel: Option<Arc<AtomicBool>>,
}

impl BuildState {
    fn add_note(&mut self, note: impl Into<String>) {
        let note = note.into();
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    fn check_live(&self, session: &Session) -> Result<(), String> {
        if self
            .cancel
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::Acquire))
        {
            return Err(
                "Result expired because the selected frame, session, or request changed.".into(),
            );
        }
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
    if trimmed.starts_with('{') || trimmed.starts_with('[') {
        return parse_strict_json(trimmed);
    }
    if trimmed.starts_with('"') {
        if let Ok(inner) = serde_json::from_str::<String>(trimmed) {
            match parse_json_container(&inner) {
                DirectJson::NotJson => {}
                other => return other,
            }
            if allow_scalars {
                return DirectJson::Parsed(Value::String(inner));
            }
        }
        return DirectJson::NotJson;
    }
    // Single-quoted Python/JS string whose contents are a strict JSON object/array.
    if trimmed.starts_with('\'') {
        if let Some(unquoted) = unquote_single(trimmed) {
            match parse_json_container(&unquoted) {
                DirectJson::NotJson => {}
                other => return other,
            }
        }
        return DirectJson::NotJson;
    }
    if !allow_scalars {
        return DirectJson::NotJson;
    }
    if is_integer_text(trimmed) {
        return match parse_exact_integer(trimmed) {
            Some(value) => DirectJson::Parsed(value),
            None => DirectJson::Rejected(
                "Integer value exceeds 64-bit JSON precision and cannot be represented losslessly."
                    .into(),
            ),
        };
    }
    parse_strict_json(trimmed)
}

fn parse_json_container(text: &str) -> DirectJson {
    let trimmed = text.trim();
    if !(trimmed.starts_with('{') || trimmed.starts_with('[')) {
        return DirectJson::NotJson;
    }
    parse_strict_json(trimmed)
}

struct StrictJsonSeed<'a> {
    duplicate_key: &'a mut Option<String>,
}

impl<'de> DeserializeSeed<'de> for StrictJsonSeed<'_> {
    type Value = Value;

    fn deserialize<D>(self, deserializer: D) -> Result<Value, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct StrictVisitor<'a> {
            duplicate_key: &'a mut Option<String>,
        }

        impl<'de> serde::de::Visitor<'de> for StrictVisitor<'_> {
            type Value = Value;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("any valid JSON value")
            }

            fn visit_bool<E>(self, value: bool) -> Result<Value, E> {
                Ok(Value::Bool(value))
            }

            fn visit_i64<E>(self, value: i64) -> Result<Value, E> {
                Ok(Value::Number(value.into()))
            }

            fn visit_u64<E>(self, value: u64) -> Result<Value, E> {
                Ok(Value::Number(value.into()))
            }

            fn visit_f64<E>(self, value: f64) -> Result<Value, E> {
                Ok(Number::from_f64(value)
                    .map(Value::Number)
                    .unwrap_or(Value::Null))
            }

            fn visit_str<E>(self, value: &str) -> Result<Value, E> {
                Ok(Value::String(value.to_owned()))
            }

            fn visit_string<E>(self, value: String) -> Result<Value, E> {
                Ok(Value::String(value))
            }

            fn visit_none<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }

            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Value, A::Error>
            where
                A: serde::de::SeqAccess<'de>,
            {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element_seed(StrictJsonSeed {
                    duplicate_key: self.duplicate_key,
                })? {
                    items.push(item);
                }
                Ok(Value::Array(items))
            }

            fn visit_map<A>(self, mut map: A) -> Result<Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                let mut object = Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    let value = map.next_value_seed(StrictJsonSeed {
                        duplicate_key: self.duplicate_key,
                    })?;
                    if object.contains_key(&key) && self.duplicate_key.is_none() {
                        *self.duplicate_key = Some(key.clone());
                    }
                    object.insert(key, value);
                }
                Ok(Value::Object(object))
            }
        }

        deserializer.deserialize_any(StrictVisitor {
            duplicate_key: self.duplicate_key,
        })
    }
}

/// Parses strict JSON text, rejecting duplicate object keys at any depth as
/// well as integer or floating-point tokens that would lose precision.
fn parse_strict_json(text: &str) -> DirectJson {
    let mut duplicate_key = None;
    let mut deserializer = serde_json::Deserializer::from_str(text);
    let value = match (StrictJsonSeed {
        duplicate_key: &mut duplicate_key,
    })
    .deserialize(&mut deserializer)
    {
        Ok(value) => value,
        Err(_) => return DirectJson::NotJson,
    };
    if deserializer.end().is_err() {
        return DirectJson::NotJson;
    }
    if let Some(key) = duplicate_key {
        return DirectJson::Rejected(format!(
            "Duplicate key \"{key}\" cannot be represented losslessly as JSON."
        ));
    }
    if let Err(reason) = validate_number_tokens(text) {
        return DirectJson::Rejected(reason);
    }
    DirectJson::Parsed(value)
}

/// Normalizes a JSON number token to `(negative, significant_digits, power_of_first_digit)`.
fn canonical_decimal(token: &str) -> Option<(bool, String, i128)> {
    let (negative, rest) = match token.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, token),
    };
    let (mantissa, exp) = match rest.find(['e', 'E']) {
        Some(pos) => {
            let exp = rest[pos + 1..].parse::<i128>().ok()?;
            (&rest[..pos], exp)
        }
        None => (rest, 0),
    };
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((int_part, frac_part)) => (int_part, frac_part),
        None => (mantissa, ""),
    };
    if int_part.is_empty()
        || !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let int_len = int_part.len() as i128;
    let mut digits = String::with_capacity(int_part.len() + frac_part.len());
    digits.push_str(int_part);
    digits.push_str(frac_part);
    let Some(first) = digits.bytes().position(|b| b != b'0') else {
        return Some((negative, String::new(), 0));
    };
    let last = digits.bytes().rposition(|b| b != b'0').unwrap();
    let power = int_len
        .checked_sub(1)?
        .checked_sub(first as i128)?
        .checked_add(exp)?;
    Some((negative, digits[first..=last].to_owned(), power))
}

fn float_token_round_trips(token: &str) -> bool {
    let Ok(value) = token.parse::<f64>() else {
        return false;
    };
    if !value.is_finite() {
        return false;
    }
    let Some(number) = Number::from_f64(value) else {
        return false;
    };
    let formatted = number.to_string();
    match (canonical_decimal(token), canonical_decimal(&formatted)) {
        (Some(orig), Some(round_tripped)) => orig == round_tripped,
        _ => false,
    }
}

/// Scans valid JSON text for number tokens outside strings that would overflow
/// `i64`/`u64` or round when parsed into `f64` and formatted back by `serde_json`.
fn validate_number_tokens(text: &str) -> Result<(), String> {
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
                if is_float {
                    if !float_token_round_trips(token) {
                        return Err(
                            "Contains a floating-point number that loses precision in JSON.".into(),
                        );
                    }
                } else if is_integer_text(token) && parse_exact_integer(token).is_none() {
                    return Err(
                        "Contains an integer exceeding 64-bit precision that would lose accuracy in JSON."
                            .into(),
                    );
                }
            }
            _ => i += 1,
        }
    }
    Ok(())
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

fn is_js_array_type(trimmed: &str) -> bool {
    if trimmed == "Array" {
        return true;
    }
    let Some(rest) = trimmed.strip_prefix("Array(") else {
        return false;
    };
    let Some(digits) = rest.strip_suffix(')') else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())
}

fn is_js_array_preview(preview: &str) -> bool {
    if preview == "Array" || preview.starts_with('[') {
        return true;
    }
    if let Some(rest) = preview.strip_prefix("Array(") {
        if let Some((digits, tail)) = rest.split_once(')') {
            return !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && (tail.is_empty() || tail.starts_with(' ') || tail.starts_with('['));
        }
    }
    if let Some(rest) = preview.strip_prefix('(') {
        if let Some((digits, tail)) = rest.split_once(')') {
            return !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && tail.trim_start().starts_with('[');
        }
    }
    false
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
    let preview = result.trim();

    // Python plain containers (matched case-sensitively so user classes like
    // `Dict`, `List`, `Tuple` are refused).
    if raw_type == "dict" {
        return Ok(ContainerKind::PythonDict);
    }
    if raw_type == "list" || raw_type == "tuple" {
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
    if is_js_array_type(raw_type) {
        if is_js_array_preview(preview) {
            return Ok(ContainerKind::JsArray);
        }
        return Err(format!(
            "Instance \"{}\" is not a plain JSON array.",
            preview_head(preview)
        ));
    }
    if raw_type == "object" || raw_type == "Object" {
        if is_js_array_preview(preview) {
            return Ok(ContainerKind::JsArray);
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
            "__proto__"
                | "special variables"
                | "function variables"
                | "class variables"
                | "protected variables"
                | "len()"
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
        ContainerKind::Sequence | ContainerKind::JsArray => unreachable!(),
    }
}

fn is_sequence_index(name: &str, index: usize) -> bool {
    let digits = name
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .unwrap_or(name);
    !digits.is_empty()
        && digits.bytes().all(|b| b.is_ascii_digit())
        && digits.parse::<usize>().ok() == Some(index)
}

fn build_container(
    session: &Session,
    reference: i64,
    kind: ContainerKind,
    named: Option<u64>,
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
    let result = build_container_inner(session, reference, kind, named, indexed, depth, state);
    state.ancestors.remove(&reference);
    result
}

fn build_container_inner(
    session: &Session,
    reference: i64,
    kind: ContainerKind,
    named: Option<u64>,
    indexed: Option<u64>,
    depth: usize,
    state: &mut BuildState,
) -> Result<Value, String> {
    let page = indexed.filter(|count| *count > MAX_CHILDREN).map(|_| Page {
        start: 0,
        count: MAX_CHILDREN,
    });
    let fetched = session
        .variables(reference, page)
        .map_err(|error| error.to_string())?;
    state.check_live(session)?;

    let mut real: Vec<&Variable> = fetched
        .iter()
        .filter(|child| !is_synthetic_child(child))
        .collect();

    let fetched_real_len = real.len() as u64;
    let truncated_local = fetched_real_len > MAX_CHILDREN;
    if truncated_local {
        real.truncate(MAX_CHILDREN as usize);
    }

    match kind {
        ContainerKind::Sequence | ContainerKind::JsArray => {
            let mut array = Vec::new();
            let mut js_length = None;
            for child in real {
                // js-debug lists `length` alongside indexed array elements.
                if kind == ContainerKind::JsArray
                    && child.name == "length"
                    && child.variables_reference == 0
                {
                    if let Ok(len) = child.value.trim().parse::<u64>() {
                        js_length = Some(len);
                        continue;
                    }
                }
                if !is_sequence_index(&child.name, array.len()) {
                    return Err(format!(
                        "Sequence entry \"{}\" is not sequential index {} and cannot be represented as JSON.",
                        child.name,
                        array.len()
                    ));
                }
                if state.nodes >= MAX_NODES {
                    return Err(format!(
                        "Result exceeds maximum JSON size ({MAX_NODES} values)."
                    ));
                }
                state.nodes += 1;
                array.push(convert_variable(session, child, depth + 1, state)?);
            }
            let got = array.len() as u64;
            if let Some(total) = indexed {
                if got < total.min(MAX_CHILDREN) {
                    state.add_note(format!("Debugger returned {got} of {total} items."));
                } else if total > MAX_CHILDREN {
                    state.add_note(format!(
                        "Truncated to the first {MAX_CHILDREN} of {total} items."
                    ));
                }
            } else if truncated_local {
                state.add_note(format!(
                    "Truncated to the first {MAX_CHILDREN} of {fetched_real_len} items."
                ));
            } else if let Some(len) = js_length {
                if len != got {
                    return Err("Sparse array cannot be represented as JSON.".into());
                }
            }
            Ok(Value::Array(array))
        }
        ContainerKind::PythonDict | ContainerKind::GoStringMap | ContainerKind::JsPlainObject => {
            let mut object = Map::new();
            for child in real {
                if state.nodes >= MAX_NODES {
                    return Err(format!(
                        "Result exceeds maximum JSON size ({MAX_NODES} values)."
                    ));
                }
                state.nodes += 1;
                let key = object_key(&child.name, kind)?;
                if object.contains_key(&key) {
                    return Err(format!(
                        "Duplicate or colliding key \"{key}\" cannot be represented losslessly as JSON."
                    ));
                }
                let value = convert_variable(session, child, depth + 1, state)?;
                object.insert(key, value);
            }
            let got = object.len() as u64;
            let announced = named.into_iter().chain(indexed).max();
            if let Some(total) = announced {
                if got < total.min(MAX_CHILDREN) {
                    state.add_note(format!("Debugger returned {got} of {total} entries."));
                } else if total > MAX_CHILDREN {
                    state.add_note(format!(
                        "Truncated to the first {MAX_CHILDREN} of {total} entries."
                    ));
                }
            } else if truncated_local {
                state.add_note(format!(
                    "Truncated to the first {MAX_CHILDREN} of {fetched_real_len} entries."
                ));
            }
            Ok(Value::Object(object))
        }
    }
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
            variable.named_children,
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

    // Valid JSON literal (double-quoted string or lossless finite float).
    if let Ok(parsed) = serde_json::from_str::<Value>(trimmed) {
        return match parsed {
            Value::Number(_) => {
                if !is_integer_text(trimmed) && !float_token_round_trips(trimmed) {
                    return Err("floating-point number loses precision in JSON.".into());
                }
                Ok(parsed)
            }
            Value::String(_) | Value::Bool(_) | Value::Null => Ok(parsed),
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
    if trimmed == "[]" || (trimmed == "()" && type_name.map(str::trim) == Some("tuple")) {
        return Ok(Value::Array(Vec::new()));
    }

    // Finite float fallback for typed floats only (never integers).
    if kind
        .as_deref()
        .is_some_and(|k| matches!(k, "float" | "float32" | "float64" | "number"))
        && float_token_round_trips(trimmed)
    {
        if let Ok(f) = trimmed.parse::<f64>() {
            if let Some(num) = Number::from_f64(f) {
                return Ok(Value::Number(num));
            }
        }
    }

    Err("cannot be safely represented as JSON.".into())
}

fn read_hex(chars: &mut std::str::Chars<'_>, count: usize) -> Option<u32> {
    let mut value = 0u32;
    for _ in 0..count {
        let digit = chars.next()?.to_digit(16)?;
        value = (value << 4) | digit;
    }
    Some(value)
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
                'x' => {
                    let code = read_hex(&mut chars, 2)?;
                    out.push(char::from(code as u8));
                }
                'u' => {
                    let code = read_hex(&mut chars, 4)?;
                    if (0xD800..=0xDBFF).contains(&code) {
                        if chars.next() != Some('\\') || chars.next() != Some('u') {
                            return None;
                        }
                        let low = read_hex(&mut chars, 4)?;
                        if !(0xDC00..=0xDFFF).contains(&low) {
                            return None;
                        }
                        let combined = 0x10000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                        out.push(char::from_u32(combined)?);
                    } else {
                        out.push(char::from_u32(code)?);
                    }
                }
                'U' => {
                    let code = read_hex(&mut chars, 8)?;
                    out.push(char::from_u32(code)?);
                }
                _ => return None,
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
        let repr = evaluation_to_json_at_epoch(Some(&session), Some(epoch), None, &eval);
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

    #[test]
    fn json_walk_stops_when_cancelled_mid_walk() {
        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_script = cancel.clone();
        let child_asked = Arc::new(AtomicBool::new(false));
        let child_asked_script = child_asked.clone();
        let (session, adapter) = open_session(move |peer| {
            let mut launch = None;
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
                            "id": 100, "name": "f", "line": 1, "column": 1,
                            "source": { "path": "/p/app.py" }
                        }] }),
                    ),
                    "evaluate" => peer.respond(
                        &message,
                        json!({
                            "result": "{'nested': {'x': 1}}",
                            "type": "dict",
                            "variablesReference": 810,
                        }),
                    ),
                    "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                        810 => {
                            // Simulate a frame/session change cancelling the walk while stopped at the same epoch.
                            cancel_script.store(true, Ordering::Release);
                            peer.respond(
                                &message,
                                json!({ "variables": [
                                    { "name": "'nested'", "value": "{'x': 1}", "type": "dict", "variablesReference": 811 },
                                ] }),
                            );
                        }
                        811 => {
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
            .evaluate("nested", Some(100), EvaluateContext::Watch)
            .unwrap();
        let epoch = session.stop_epoch();
        let repr = evaluation_to_json_at_epoch(Some(&session), Some(epoch), Some(cancel), &eval);
        assert!(
            matches!(repr, JsonRepresentation::Unavailable { ref reason } if reason.contains("expired")),
            "expected cancelled walk refusal, got {repr:?}"
        );
        assert!(
            !child_asked.load(Ordering::SeqCst),
            "walk must stop before sending further variables requests after cancellation"
        );

        drop(session);
        adapter.join().unwrap();
    }

    #[test]
    fn direct_json_rejects_lossy_floats_and_duplicate_keys_at_any_depth() {
        // Non-round-tripping float in object, in single-quoted JSON string, and as scalar.
        let lossy_obj = leaf_eval(r#"{"amount": 12345678901234567.89}"#, Some("str"));
        assert!(
            matches!(
                evaluation_to_json(None, &lossy_obj),
                JsonRepresentation::Unavailable { ref reason } if reason.contains("precision")
            ),
            "lossy float must be refused"
        );
        let lossy_quoted = leaf_eval(r#"'{"amount": 12345678901234567.89}'"#, Some("str"));
        assert!(matches!(
            evaluation_to_json(None, &lossy_quoted),
            JsonRepresentation::Unavailable { ref reason } if reason.contains("precision")
        ));
        let lossy_scalar = leaf_eval("12345678901234567.89", Some("float"));
        assert!(matches!(
            evaluation_to_json(None, &lossy_scalar),
            JsonRepresentation::Unavailable { ref reason } if reason.contains("precision")
        ));
        let underflow = leaf_eval(r#"{"tiny": 1e-400}"#, Some("str"));
        assert!(matches!(
            evaluation_to_json(None, &underflow),
            JsonRepresentation::Unavailable { ref reason } if reason.contains("precision")
        ));

        // Lossless floats (including exponent / trailing zero forms) remain available.
        let lossless = leaf_eval(
            r#"{"pi": 3.14, "e": 1e2, "half": 1.50, "text": "12345678901234567.89"}"#,
            Some("str"),
        );
        match evaluation_to_json(None, &lossless) {
            JsonRepresentation::Available {
                text, incomplete, ..
            } => {
                assert!(!incomplete);
                let parsed: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(parsed["pi"], json!(3.14));
                assert_eq!(parsed["e"], json!(100.0));
                assert_eq!(parsed["half"], json!(1.5));
                assert_eq!(parsed["text"], json!("12345678901234567.89"));
            }
            other => panic!("expected lossless JSON, got {other:?}"),
        }

        // Duplicate keys at top level, nested inside arrays/objects, Unicode-escaped, and quoted.
        for (input, expected_key) in [
            (r#"{"a": 1, "a": 2}"#, "a"),
            (r#"{"outer": [{"b": 1, "b": 2}]}"#, "b"),
            (r#"{"a": 1, "\u0061": 2}"#, "a"),
            (r#"'{"nested": {"dup": 1, "dup": 2}}'"#, "dup"),
            (r#""{\"a\": 1, \"a\": 2}""#, "a"),
        ] {
            let eval = leaf_eval(input, Some("str"));
            assert!(
                matches!(
                    evaluation_to_json(None, &eval),
                    JsonRepresentation::Unavailable { ref reason }
                        if reason.contains("Duplicate key") && reason.contains(expected_key)
                ),
                "expected duplicate key refusal for {input}"
            );
        }
    }

    #[test]
    fn sequence_validation_case_sensitivity_adapter_limits_and_single_quote_escapes() {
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
                        "py_class_list" => peer.respond(
                            &message,
                            json!({
                                "result": "List(x=1, y=2)",
                                "type": "List",
                                "variablesReference": 900,
                            }),
                        ),
                        "py_class_tuple" => peer.respond(
                            &message,
                            json!({
                                "result": "Tuple(x=1, y=2)",
                                "type": "Tuple",
                                "variablesReference": 900,
                            }),
                        ),
                        "py_class_dict" => peer.respond(
                            &message,
                            json!({
                                "result": "Dict(x=1, y=2)",
                                "type": "Dict",
                                "variablesReference": 900,
                            }),
                        ),
                        "py_class_array_preview" => peer.respond(
                            &message,
                            json!({
                                "result": "Array(x=1, y=2)",
                                "type": "Array",
                                "variablesReference": 900,
                            }),
                        ),
                        "py_class_array_bare" => peer.respond(
                            &message,
                            json!({
                                "result": "Array",
                                "type": "Array",
                                "variablesReference": 900,
                            }),
                        ),
                        "js_sparse" => peer.respond(
                            &message,
                            json!({
                                "result": "Array(3) [1, <1 empty item>, 3]",
                                "type": "object",
                                "variablesReference": 901,
                            }),
                        ),
                        "js_trailing_hole" => peer.respond(
                            &message,
                            json!({
                                "result": "Array(3) [1, 2, <1 empty item>]",
                                "type": "object",
                                "variablesReference": 902,
                            }),
                        ),
                        "js_extra_prop" => peer.respond(
                            &message,
                            json!({
                                "result": "Array(2) [1, 2]",
                                "type": "object",
                                "variablesReference": 903,
                            }),
                        ),
                        "go_slice" => peer.respond(
                            &message,
                            json!({
                                "result": "[]int len: 2, cap: 2",
                                "type": "[]int",
                                "variablesReference": 904,
                                "indexedVariables": 2,
                            }),
                        ),
                        "js_valid_array" => peer.respond(
                            &message,
                            json!({
                                "result": "Array(2) [1, 2]",
                                "type": "object",
                                "variablesReference": 905,
                                "indexedVariables": 2,
                            }),
                        ),
                        "capped_list" => peer.respond(
                            &message,
                            json!({
                                "result": "[0, 1, 2]",
                                "type": "list",
                                "variablesReference": 906,
                                "indexedVariables": 50,
                            }),
                        ),
                        "capped_paged_list" => peer.respond(
                            &message,
                            json!({
                                "result": "[0, 1, 2, ...]",
                                "type": "list",
                                "variablesReference": 907,
                                "indexedVariables": 250,
                            }),
                        ),
                        "capped_dict" => peer.respond(
                            &message,
                            json!({
                                "result": "{'a': 1, 'b': 2}",
                                "type": "dict",
                                "variablesReference": 908,
                                "namedVariables": 20,
                            }),
                        ),
                        "escapes_ok" => peer.respond(
                            &message,
                            json!({
                                "result": "{'nul': 'a\\x00b', 'u': 'a\\u00e9b', 'U': 'a\\U0001f600b', 'sur': 'a\\uD83D\\uDE00b'}",
                                "type": "dict",
                                "variablesReference": 909,
                            }),
                        ),
                        "escape_unknown" => peer.respond(
                            &message,
                            json!({
                                "result": "{'bad': 'a\\zb'}",
                                "type": "dict",
                                "variablesReference": 910,
                            }),
                        ),
                        "escape_bad_hex" => peer.respond(
                            &message,
                            json!({
                                "result": "{'bad': 'a\\x0g'}",
                                "type": "dict",
                                "variablesReference": 911,
                            }),
                        ),
                        "escape_lone_surrogate" => peer.respond(
                            &message,
                            json!({
                                "result": "{'bad': 'a\\uD800b'}",
                                "type": "dict",
                                "variablesReference": 912,
                            }),
                        ),
                        _ => peer
                            .respond(&message, json!({ "result": "0", "variablesReference": 0 })),
                    },
                    "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                        900 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "x", "value": "1", "type": "int", "variablesReference": 0 },
                                { "name": "y", "value": "2", "type": "int", "variablesReference": 0 },
                            ] }),
                        ),
                        901 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "0", "value": "1", "type": "number", "variablesReference": 0 },
                                { "name": "2", "value": "3", "type": "number", "variablesReference": 0 },
                                { "name": "length", "value": "3", "type": "number", "variablesReference": 0 },
                            ] }),
                        ),
                        902 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "0", "value": "1", "type": "number", "variablesReference": 0 },
                                { "name": "1", "value": "2", "type": "number", "variablesReference": 0 },
                                { "name": "length", "value": "3", "type": "number", "variablesReference": 0 },
                            ] }),
                        ),
                        903 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "0", "value": "1", "type": "number", "variablesReference": 0 },
                                { "name": "1", "value": "2", "type": "number", "variablesReference": 0 },
                                { "name": "foo", "value": "1", "type": "number", "variablesReference": 0 },
                                { "name": "length", "value": "2", "type": "number", "variablesReference": 0 },
                            ] }),
                        ),
                        904 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "[0]", "value": "10", "type": "int", "variablesReference": 0 },
                                { "name": "[1]", "value": "20", "type": "int", "variablesReference": 0 },
                            ] }),
                        ),
                        905 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "0", "value": "1", "type": "number", "variablesReference": 0 },
                                { "name": "1", "value": "2", "type": "number", "variablesReference": 0 },
                                { "name": "length", "value": "2", "type": "number", "variablesReference": 0 },
                            ] }),
                        ),
                        906 => {
                            let items: Vec<Value> = (0..10)
                                .map(|i| json!({ "name": i.to_string(), "value": i.to_string(), "type": "int", "variablesReference": 0 }))
                                .collect();
                            peer.respond(&message, json!({ "variables": items }));
                        }
                        907 => {
                            let items: Vec<Value> = (0..50)
                                .map(|i| json!({ "name": i.to_string(), "value": i.to_string(), "type": "int", "variablesReference": 0 }))
                                .collect();
                            peer.respond(&message, json!({ "variables": items }));
                        }
                        908 => {
                            let entries: Vec<Value> = (0..5)
                                .map(|i| json!({ "name": format!("'k{i}'"), "value": i.to_string(), "type": "int", "variablesReference": 0 }))
                                .collect();
                            peer.respond(&message, json!({ "variables": entries }));
                        }
                        909 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'nul'", "value": "'a\\x00b'", "type": "str", "variablesReference": 0 },
                                { "name": "'u'", "value": "'a\\u00e9b'", "type": "str", "variablesReference": 0 },
                                { "name": "'U'", "value": "'a\\U0001f600b'", "type": "str", "variablesReference": 0 },
                                { "name": "'sur'", "value": "'a\\uD83D\\uDE00b'", "type": "str", "variablesReference": 0 },
                            ] }),
                        ),
                        910 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'bad'", "value": "'a\\zb'", "type": "str", "variablesReference": 0 },
                            ] }),
                        ),
                        911 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'bad'", "value": "'a\\x0g'", "type": "str", "variablesReference": 0 },
                            ] }),
                        ),
                        912 => peer.respond(
                            &message,
                            json!({ "variables": [
                                { "name": "'bad'", "value": "'a\\uD800b'", "type": "str", "variablesReference": 0 },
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

        // Python user classes named List, Tuple, Dict, Array and non-plain JS arrays are refused.
        for expr in [
            "py_class_list",
            "py_class_tuple",
            "py_class_dict",
            "py_class_array_preview",
            "py_class_array_bare",
            "js_sparse",
            "js_trailing_hole",
            "js_extra_prop",
        ] {
            let eval = session
                .evaluate(expr, Some(100), EvaluateContext::Watch)
                .unwrap();
            assert!(
                matches!(
                    evaluation_to_json(Some(&session), &eval),
                    JsonRepresentation::Unavailable { .. }
                ),
                "{expr} must not produce JSON"
            );
        }

        // Valid Go slice ([i]) and valid JS Array (i + length) succeed.
        let go_slice = session
            .evaluate("go_slice", Some(100), EvaluateContext::Watch)
            .unwrap();
        match evaluation_to_json(Some(&session), &go_slice) {
            JsonRepresentation::Available {
                text, incomplete, ..
            } => {
                assert!(!incomplete);
                assert_eq!(
                    serde_json::from_str::<Value>(&text).unwrap(),
                    json!([10, 20])
                );
            }
            other => panic!("expected JSON for Go slice, got {other:?}"),
        }
        let js_array = session
            .evaluate("js_valid_array", Some(100), EvaluateContext::Watch)
            .unwrap();
        match evaluation_to_json(Some(&session), &js_array) {
            JsonRepresentation::Available {
                text, incomplete, ..
            } => {
                assert!(!incomplete);
                assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), json!([1, 2]));
            }
            other => panic!("expected JSON for JS array, got {other:?}"),
        }

        // Adapter-limited child lists (indexedVariables and namedVariables) are marked incomplete.
        for (expr, got, total) in [
            ("capped_list", "10", "50"),
            ("capped_paged_list", "50", "250"),
            ("capped_dict", "5", "20"),
        ] {
            let eval = session
                .evaluate(expr, Some(100), EvaluateContext::Watch)
                .unwrap();
            match evaluation_to_json(Some(&session), &eval) {
                JsonRepresentation::Available {
                    incomplete, note, ..
                } => {
                    assert!(incomplete, "{expr} must be marked incomplete");
                    let note = note.unwrap_or_default();
                    assert!(
                        note.contains(got) && note.contains(total),
                        "expected note for {expr} to mention {got} and {total}, got {note}"
                    );
                }
                other => panic!("expected incomplete JSON for {expr}, got {other:?}"),
            }
        }

        // Single-quoted \x, \u, \U escapes decode properly; unknown/invalid escapes make JSON unavailable.
        let escapes_ok = session
            .evaluate("escapes_ok", Some(100), EvaluateContext::Watch)
            .unwrap();
        match evaluation_to_json(Some(&session), &escapes_ok) {
            JsonRepresentation::Available {
                text, incomplete, ..
            } => {
                assert!(!incomplete);
                let parsed: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(
                    parsed,
                    json!({
                        "nul": "a\u{0000}b",
                        "u": "a\u{00e9}b",
                        "U": "a\u{1f600}b",
                        "sur": "a\u{1f600}b",
                    })
                );
            }
            other => panic!("expected decoded escapes JSON, got {other:?}"),
        }
        for expr in ["escape_unknown", "escape_bad_hex", "escape_lone_surrogate"] {
            let eval = session
                .evaluate(expr, Some(100), EvaluateContext::Watch)
                .unwrap();
            assert!(
                matches!(
                    evaluation_to_json(Some(&session), &eval),
                    JsonRepresentation::Unavailable { .. }
                ),
                "{expr} must refuse unknown or invalid escape"
            );
        }

        drop(session);
        adapter.join().unwrap();
    }

    #[test]
    fn zero_padded_python_indices_and_go_map_indexed_completeness() {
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
                        "padded_list" => peer.respond(
                            &message,
                            json!({
                                "result": "list(12)",
                                "type": "list",
                                "variablesReference": 950,
                                "indexedVariables": 12,
                            }),
                        ),
                        "dict_with_padded_list" => peer.respond(
                            &message,
                            json!({
                                "result": "{'items': [0, 1, ...]}",
                                "type": "dict",
                                "variablesReference": 951,
                                "namedVariables": 1,
                            }),
                        ),
                        "go_map_capped" => peer.respond(
                            &message,
                            json!({
                                "result": "map[string]int len: 100",
                                "type": "map[string]int",
                                "variablesReference": 952,
                                "indexedVariables": 100,
                            }),
                        ),
                        "go_map_paged" => peer.respond(
                            &message,
                            json!({
                                "result": "map[string]int len: 300",
                                "type": "map[string]int",
                                "variablesReference": 953,
                                "indexedVariables": 300,
                            }),
                        ),
                        _ => peer
                            .respond(&message, json!({ "result": "0", "variablesReference": 0 })),
                    },
                    "variables" => match arguments["variablesReference"].as_i64().unwrap() {
                        950 => {
                            let items: Vec<Value> = (0..12)
                                .map(|i| {
                                    json!({
                                        "name": format!("{i:02}"),
                                        "value": i.to_string(),
                                        "type": "int",
                                        "variablesReference": 0,
                                    })
                                })
                                .collect();
                            peer.respond(&message, json!({ "variables": items }));
                        }
                        951 => peer.respond(
                            &message,
                            json!({ "variables": [
                                {
                                    "name": "'items'",
                                    "value": "[0, 1, ...]",
                                    "type": "list",
                                    "variablesReference": 950,
                                    "indexedVariables": 12,
                                },
                            ] }),
                        ),
                        952 => {
                            let entries: Vec<Value> = (0..64)
                                .map(|i| {
                                    json!({
                                        "name": format!("\"k{i}\""),
                                        "value": i.to_string(),
                                        "type": "int",
                                        "variablesReference": 0,
                                    })
                                })
                                .collect();
                            peer.respond(&message, json!({ "variables": entries }));
                        }
                        953 => {
                            let start = arguments["start"].as_u64().unwrap_or(0);
                            let count = arguments["count"].as_u64().unwrap_or(300);
                            let entries: Vec<Value> = (start..(start + count).min(300))
                                .map(|i| {
                                    json!({
                                        "name": format!("\"k{i}\""),
                                        "value": i.to_string(),
                                        "type": "int",
                                        "variablesReference": 0,
                                    })
                                })
                                .collect();
                            peer.respond(&message, json!({ "variables": entries }));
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

        let expected_list: Vec<Value> = (0..12).map(|i| json!(i)).collect();

        // debugpy zero-pads list indices (`00` .. `11`) when length >= 10.
        let padded = session
            .evaluate("padded_list", Some(100), EvaluateContext::Watch)
            .unwrap();
        match evaluation_to_json(Some(&session), &padded) {
            JsonRepresentation::Available {
                text, incomplete, ..
            } => {
                assert!(!incomplete);
                assert_eq!(
                    serde_json::from_str::<Value>(&text).unwrap(),
                    Value::Array(expected_list.clone())
                );
            }
            other => panic!("expected JSON for zero-padded list, got {other:?}"),
        }

        // Dict containing a zero-padded list converts cleanly.
        let wrapped = session
            .evaluate("dict_with_padded_list", Some(100), EvaluateContext::Watch)
            .unwrap();
        match evaluation_to_json(Some(&session), &wrapped) {
            JsonRepresentation::Available {
                text, incomplete, ..
            } => {
                assert!(!incomplete);
                assert_eq!(
                    serde_json::from_str::<Value>(&text).unwrap(),
                    json!({ "items": expected_list })
                );
            }
            other => panic!("expected JSON for dict containing zero-padded list, got {other:?}"),
        }

        // Go map[string]... with indexedVariables: 100 returning 64 entries is marked incomplete.
        let go_capped = session
            .evaluate("go_map_capped", Some(100), EvaluateContext::Watch)
            .unwrap();
        match evaluation_to_json(Some(&session), &go_capped) {
            JsonRepresentation::Available {
                text,
                incomplete,
                note,
            } => {
                assert!(
                    incomplete,
                    "adapter-capped Go map must be marked incomplete"
                );
                let note = note.unwrap_or_default();
                assert!(
                    note.contains("64") && note.contains("100"),
                    "expected note to mention 64 and 100, got {note}"
                );
                let parsed: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(parsed.as_object().unwrap().len(), 64);
            }
            other => panic!("expected incomplete JSON for capped Go map, got {other:?}"),
        }

        // Go map[string]... with indexedVariables: 300 paged to 200 entries is marked incomplete.
        let go_paged = session
            .evaluate("go_map_paged", Some(100), EvaluateContext::Watch)
            .unwrap();
        match evaluation_to_json(Some(&session), &go_paged) {
            JsonRepresentation::Available {
                text,
                incomplete,
                note,
            } => {
                assert!(incomplete, "paged Go map must be marked incomplete");
                let note = note.unwrap_or_default();
                assert!(
                    note.contains("200") && note.contains("300"),
                    "expected note to mention 200 and 300, got {note}"
                );
                let parsed: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(parsed.as_object().unwrap().len(), 200);
            }
            other => panic!("expected incomplete JSON for paged Go map, got {other:?}"),
        }

        drop(session);
        adapter.join().unwrap();
    }
}
