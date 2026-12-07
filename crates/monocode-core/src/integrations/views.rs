//! A monday board's saved views (`boards { views { … } }`) and their item
//! filters, applied locally to the cached items.
//!
//! A view's filter arrives as monday's `ItemsQueryGroup` shape in its
//! `filter` field (`{"operator": "and", "rules": [{"column_id",
//! "compare_value", "operator"}], "groups": [...]}`), and in older or other
//! shapes inside `settings_str` (`filter`/`rules`, `filters` keyed by column,
//! `group_ids`, `term`). [`parse_view`] reads all of them into one
//! [`ViewFilter`]; [`ViewFilter::matches`] answers for one item. Rules the
//! local matcher cannot translate (relative dates, dropdown ids, teams, …)
//! are skipped, and [`ViewFilter::partial`] says so, so the board can show
//! that the view is only partly applied.
use super::{BoardSchema, WorkItem};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How the board draws a view's tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewKind {
    #[default]
    Table,
    Kanban,
    /// Timeline, calendar, gantt, chart, …: items, drawn another way.
    Other,
}

/// One saved view of a board.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BoardView {
    pub id: String,
    pub name: String,
    pub kind: ViewKind,
    pub filter: ViewFilter,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Join {
    #[default]
    And,
    Or,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    AnyOf,
    NotAnyOf,
    IsEmpty,
    IsNotEmpty,
    ContainsText,
    NotContainsText,
    GreaterThan,
    GreaterThanOrEquals,
    LowerThan,
    LowerThanOrEqual,
    Between,
    /// An operator the matcher does not know; the rule is skipped.
    Other,
}

impl Op {
    fn parse(text: &str) -> Op {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "any_of" => Op::AnyOf,
            "not_any_of" => Op::NotAnyOf,
            "is_empty" => Op::IsEmpty,
            "is_not_empty" => Op::IsNotEmpty,
            "contains_text" | "contains_terms" => Op::ContainsText,
            "not_contains_text" => Op::NotContainsText,
            "greater_than" => Op::GreaterThan,
            "greater_than_or_equals" => Op::GreaterThanOrEquals,
            "lower_than" => Op::LowerThan,
            "lower_than_or_equal" | "lower_than_or_equals" => Op::LowerThanOrEqual,
            "between" => Op::Between,
            _ => Op::Other,
        }
    }
}

/// One condition on a column.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub column: String,
    pub op: Op,
    /// `compare_value`, as strings (label ids, `person-123`,
    /// `assigned_to_me`, group ids, dates, numbers, text).
    #[serde(default)]
    pub values: Vec<String>,
}

/// A view's filter: rules joined by `join`, nested groups, the groups of
/// the board it keeps and a text search.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ViewFilter {
    pub join: Join,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Rule>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nested: Vec<ViewFilter>,
    /// Board group ids; empty keeps every group.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// Parts of the view's settings that were not understood at all.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unreadable: bool,
}

/// The view's filter applied to one item: `None` when the rule cannot be
/// translated.
type Verdict = Option<bool>;

impl ViewFilter {
    /// Whether it keeps every item.
    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
            && self.nested.iter().all(ViewFilter::is_empty)
            && self.groups.is_empty()
            && self.text.as_deref().is_none_or(|t| t.trim().is_empty())
    }

    /// Some rule cannot be applied locally (or some setting was not read),
    /// so the board shows more items than monday.com would.
    pub fn partial(&self, schema: &BoardSchema) -> bool {
        self.unreadable
            || self.rules.iter().any(|r| !supported(r, schema))
            || self.nested.iter().any(|n| n.partial(schema))
    }

    /// Whether `item` stays. `me` is the signed-in user's monday id.
    pub fn matches(&self, item: &WorkItem, schema: &BoardSchema, me: Option<&str>) -> bool {
        if !self.groups.is_empty()
            && !item
                .group
                .as_ref()
                .is_some_and(|g| self.groups.contains(&g.id))
        {
            return false;
        }
        if let Some(text) = self
            .text
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
        {
            if !item.title.to_lowercase().contains(&text.to_lowercase()) {
                return false;
            }
        }
        self.verdict(item, schema, me).unwrap_or(true)
    }

    fn verdict(&self, item: &WorkItem, schema: &BoardSchema, me: Option<&str>) -> Verdict {
        let verdicts = self
            .rules
            .iter()
            .map(|r| rule_verdict(r, item, schema, me))
            .chain(self.nested.iter().map(|n| {
                let group_ok = n.groups.is_empty()
                    || item
                        .group
                        .as_ref()
                        .is_some_and(|g| n.groups.contains(&g.id));
                if !group_ok {
                    Some(false)
                } else {
                    n.verdict(item, schema, me)
                }
            }))
            // Untranslatable parts drop out.
            .flatten()
            .collect::<Vec<bool>>();
        if verdicts.is_empty() {
            return None;
        }
        Some(match self.join {
            Join::And => verdicts.into_iter().all(|v| v),
            Join::Or => verdicts.into_iter().any(|v| v),
        })
    }
}

/// What an item holds in `column`, for the matcher.
enum Value_<'a> {
    Status(Option<&'a str>),
    People(&'a [String]),
    Text(&'a str),
    /// A dropdown's labels as monday writes them: `A, B`.
    Labels(&'a str),
    Group(Option<&'a str>),
    Name(&'a str),
}

fn column_kind<'a>(schema: &'a BoardSchema, column: &str) -> &'a str {
    schema.column(column).map_or("", |c| c.kind.as_str())
}

fn value_of<'a>(item: &'a WorkItem, schema: &BoardSchema, column: &str) -> Value_<'a> {
    match column {
        "group" | "group_id" => return Value_::Group(item.group.as_ref().map(|g| g.id.as_str())),
        "name" => return Value_::Name(&item.title),
        _ => {}
    }
    match column_kind(schema, column) {
        "status" => Value_::Status(
            item.statuses
                .iter()
                .find(|s| s.column == column)
                .map(|s| s.label.as_str())
                .filter(|l| !l.is_empty()),
        ),
        "people" | "multiple-person" => Value_::People(
            item.people
                .iter()
                .find(|p| p.column == column)
                .map_or(&[][..], |p| p.people.as_slice()),
        ),
        "dropdown" => Value_::Labels(item.cell(column).map_or("", |c| c.text.as_str())),
        _ => Value_::Text(item.cell(column).map_or("", |c| {
            if c.text.is_empty() && !c.ids.is_empty() {
                "linked"
            } else {
                c.text.as_str()
            }
        })),
    }
}

/// A status label's text for one of the ids a rule names, if the schema
/// knows it. monday's empty label is id 5 on every status column.
fn status_label<'a>(schema: &'a BoardSchema, column: &str, id: &'a str) -> Option<Option<&'a str>> {
    if let Some(label) = schema.status_label(column, id) {
        return Some(Some(label));
    }
    // A label written out rather than its id (`contains_terms`, older views).
    if let Some(option) = schema
        .status_options(column)
        .iter()
        .find(|o| o.label.eq_ignore_ascii_case(id))
    {
        return Some(Some(option.label.as_str()));
    }
    (id == "5").then_some(None)
}

/// A dropdown label's text for an id a rule names: its label in the
/// schema, or the label itself when the view wrote it out.
fn dropdown_label<'a>(schema: &'a BoardSchema, column: &str, id: &'a str) -> Option<&'a str> {
    schema.dropdown_label(column, id).or_else(|| {
        schema
            .dropdown_ids
            .iter()
            .find(|(c, _)| c == column)
            .and_then(|(_, labels)| labels.iter().find(|(_, l)| l.eq_ignore_ascii_case(id)))
            .map(|(_, l)| l.as_str())
    })
}

fn supported(rule: &Rule, schema: &BoardSchema) -> bool {
    if rule.op == Op::Other {
        return false;
    }
    if matches!(rule.op, Op::IsEmpty | Op::IsNotEmpty) {
        return true;
    }
    match rule.column.as_str() {
        "group" | "group_id" => return matches!(rule.op, Op::AnyOf | Op::NotAnyOf),
        "name" => return matches!(rule.op, Op::ContainsText | Op::NotContainsText),
        _ => {}
    }
    let kind = column_kind(schema, &rule.column);
    match kind {
        "status" => {
            matches!(rule.op, Op::AnyOf | Op::NotAnyOf | Op::ContainsText)
                && rule
                    .values
                    .iter()
                    .all(|v| status_label(schema, &rule.column, v).is_some())
        }
        "dropdown" => match rule.op {
            Op::AnyOf | Op::NotAnyOf => rule
                .values
                .iter()
                .all(|v| dropdown_label(schema, &rule.column, v).is_some()),
            Op::ContainsText | Op::NotContainsText => true,
            _ => false,
        },
        "people" | "multiple-person" => {
            matches!(rule.op, Op::AnyOf | Op::NotAnyOf)
                && rule
                    .values
                    .iter()
                    .all(|v| v == "assigned_to_me" || v.starts_with("person-"))
        }
        "numbers" => {
            matches!(
                rule.op,
                Op::GreaterThan
                    | Op::GreaterThanOrEquals
                    | Op::LowerThan
                    | Op::LowerThanOrEqual
                    | Op::AnyOf
                    | Op::Between
            ) && rule.values.iter().all(|v| v.parse::<f64>().is_ok())
        }
        "date" => {
            matches!(
                rule.op,
                Op::GreaterThan
                    | Op::GreaterThanOrEquals
                    | Op::LowerThan
                    | Op::LowerThanOrEqual
                    | Op::Between
            ) && rule
                .values
                .iter()
                .all(|v| chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d").is_ok())
        }
        "" => false,
        // Text-like cells: free text matches.
        _ => matches!(rule.op, Op::ContainsText | Op::NotContainsText),
    }
}

fn rule_verdict(rule: &Rule, item: &WorkItem, schema: &BoardSchema, me: Option<&str>) -> Verdict {
    if !supported(rule, schema) {
        return None;
    }
    let value = value_of(item, schema, &rule.column);
    let empty = match &value {
        Value_::Status(label) => label.is_none(),
        Value_::People(ids) => ids.is_empty(),
        Value_::Text(text) | Value_::Name(text) | Value_::Labels(text) => text.trim().is_empty(),
        Value_::Group(id) => id.is_none(),
    };
    match rule.op {
        Op::IsEmpty => return Some(empty),
        Op::IsNotEmpty => return Some(!empty),
        _ => {}
    }
    let any = match &value {
        Value_::Status(label) => rule
            .values
            .iter()
            .any(|v| status_label(schema, &rule.column, v).is_some_and(|wanted| wanted == *label)),
        Value_::People(ids) => rule.values.iter().any(|v| {
            let wanted = if v == "assigned_to_me" {
                me
            } else {
                v.strip_prefix("person-")
            };
            wanted.is_some_and(|w| ids.iter().any(|id| id == w))
        }),
        Value_::Group(id) => id.is_some_and(|id| rule.values.iter().any(|v| v == id)),
        Value_::Labels(text) => match rule.op {
            Op::ContainsText | Op::NotContainsText => {
                let text = text.to_lowercase();
                rule.values.iter().any(|v| text.contains(&v.to_lowercase()))
            }
            _ => rule.values.iter().any(|v| {
                dropdown_label(schema, &rule.column, v).is_some_and(|wanted| {
                    text.split(", ")
                        .any(|have| have.trim().eq_ignore_ascii_case(wanted))
                })
            }),
        },
        Value_::Text(text) | Value_::Name(text) => match rule.op {
            Op::ContainsText | Op::NotContainsText => {
                let text = text.to_lowercase();
                rule.values.iter().any(|v| text.contains(&v.to_lowercase()))
            }
            _ => return Some(compare(rule, text)),
        },
    };
    Some(match rule.op {
        Op::NotAnyOf | Op::NotContainsText => !any,
        _ => any,
    })
}

/// Numbers and dates against the rule's bounds.
fn compare(rule: &Rule, text: &str) -> bool {
    let key = |s: &str| -> Option<f64> {
        let s = s.trim();
        if let Ok(n) = s.parse::<f64>() {
            return Some(n);
        }
        let day = s.get(..10).unwrap_or(s);
        chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d")
            .ok()
            .map(|d| d.num_days_from_ce() as f64)
    };
    use chrono::Datelike;
    let Some(have) = key(text) else {
        return false;
    };
    let bounds: Vec<f64> = rule.values.iter().filter_map(|v| key(v)).collect();
    let first = bounds.first().copied();
    match rule.op {
        Op::GreaterThan => first.is_some_and(|b| have > b),
        Op::GreaterThanOrEquals => first.is_some_and(|b| have >= b),
        Op::LowerThan => first.is_some_and(|b| have < b),
        Op::LowerThanOrEqual => first.is_some_and(|b| have <= b),
        Op::Between => match bounds.as_slice() {
            [low, high, ..] => have >= *low && have <= *high,
            _ => false,
        },
        Op::AnyOf => bounds.iter().any(|b| (have - b).abs() < 1e-9),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Parsing.

fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

/// `compare_value`: a list, a single value, or objects with an id/value.
fn values(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(list)) => list
            .iter()
            .filter_map(|v| match v {
                Value::Object(_) => v
                    .get("id")
                    .or_else(|| v.get("value"))
                    .or_else(|| v.get("compare_value"))
                    .and_then(text_of),
                other => text_of(other),
            })
            .collect(),
        Some(other) => text_of(other).into_iter().collect(),
        None => Vec::new(),
    }
}

fn json(value: Option<&Value>) -> Value {
    match value {
        Some(Value::String(s)) => serde_json::from_str(s).unwrap_or(Value::Null),
        Some(other) => other.clone(),
        None => Value::Null,
    }
}

/// monday's `ItemsQueryGroup`: `{operator, rules, groups}`.
fn query_group(value: &Value) -> ViewFilter {
    let mut filter = ViewFilter {
        join: match value.get("operator").and_then(Value::as_str) {
            Some(op) if op.eq_ignore_ascii_case("or") => Join::Or,
            _ => Join::And,
        },
        ..Default::default()
    };
    for rule in value
        .get("rules")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let Some(column) = rule
            .get("column_id")
            .or_else(|| rule.get("columnId"))
            .and_then(text_of)
        else {
            filter.unreadable = true;
            continue;
        };
        filter.rules.push(Rule {
            column,
            op: Op::parse(rule.get("operator").and_then(Value::as_str).unwrap_or("")),
            values: values(
                rule.get("compare_value")
                    .or_else(|| rule.get("compareValue")),
            ),
        });
    }
    for nested in value
        .get("groups")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        match nested {
            // Board group ids, as some settings keep them.
            Value::String(_) | Value::Number(_) => filter.groups.extend(text_of(nested)),
            Value::Object(_) => filter.nested.push(query_group(nested)),
            _ => {}
        }
    }
    filter
}

/// The filter in a view's settings (`settings_str` or `settings`), in the
/// shapes seen there.
fn settings_filter(settings: &Value) -> ViewFilter {
    if let Some(group) = settings
        .get("filter")
        .or_else(|| settings.get("query_params"))
        .filter(|v| v.is_object())
    {
        let group = group.get("rules").map_or_else(
            || group.get("filter").cloned().unwrap_or(Value::Null),
            |_| group.clone(),
        );
        let mut filter = query_group(&group);
        read_extras(settings, &mut filter);
        return filter;
    }
    let mut filter = if settings.get("rules").is_some() {
        query_group(settings)
    } else {
        ViewFilter::default()
    };
    // `"filters": {"status": [1, 2], "person": ["person-7"]}` or a list of rules.
    match settings.get("filters") {
        Some(Value::Object(columns)) => {
            for (column, wanted) in columns {
                let values = values(Some(wanted));
                if !values.is_empty() {
                    filter.rules.push(Rule {
                        column: column.clone(),
                        op: Op::AnyOf,
                        values,
                    });
                }
            }
        }
        Some(Value::Array(rules)) if !rules.is_empty() => {
            let more = query_group(&serde_json::json!({ "rules": rules }));
            filter.unreadable |= more.unreadable;
            filter.rules.extend(more.rules);
        }
        _ => {}
    }
    read_extras(settings, &mut filter);
    filter
}

fn read_extras(settings: &Value, filter: &mut ViewFilter) {
    for key in ["group_ids", "groupIds", "groups"] {
        if let Some(Value::Array(ids)) = settings.get(key) {
            filter.groups.extend(ids.iter().filter_map(|v| match v {
                Value::Object(_) => v.get("id").and_then(text_of),
                other => text_of(other),
            }));
        }
    }
    for key in ["term", "filter_by_text", "search"] {
        if let Some(text) = settings.get(key).and_then(text_of) {
            filter.text = Some(text);
        }
    }
}

fn kind_of(kind: &str) -> Option<ViewKind> {
    let kind = kind.to_ascii_lowercase();
    if ["form", "dashboard", "app", "doc", "files", "file"]
        .iter()
        .any(|k| {
            kind == *k
                || kind.starts_with(&format!("{k}boardview"))
                || kind.contains(&format!("{k}_view"))
        })
    {
        return None;
    }
    Some(if kind.contains("kanban") {
        ViewKind::Kanban
    } else if kind.is_empty()
        || kind.contains("table")
        || kind == "featureboardview"
        || kind == "board"
    {
        ViewKind::Table
    } else {
        ViewKind::Other
    })
}

/// One entry of `boards { views { id name type filter settings_str } }`;
/// `None` for views that show no items (forms, dashboards, apps).
pub fn parse_view(value: &Value) -> Option<BoardView> {
    let id = value.get("id").and_then(text_of)?;
    let kind = kind_of(value.get("type").and_then(Value::as_str).unwrap_or(""))?;
    let typed = json(value.get("filter"));
    let mut filter = if typed.is_object() {
        query_group(&typed)
    } else {
        ViewFilter::default()
    };
    let settings = json(value.get("settings").or_else(|| value.get("settings_str")));
    if settings.is_object() {
        let from_settings = settings_filter(&settings);
        if filter.is_empty() {
            filter = from_settings;
        } else {
            // The typed filter wins; the settings may still add a search
            // or groups.
            if filter.groups.is_empty() {
                filter.groups = from_settings.groups;
            }
            if filter.text.is_none() {
                filter.text = from_settings.text;
            }
        }
    } else if value
        .get("settings_str")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty() && s.trim() != "{}")
    {
        filter.unreadable = true;
    }
    Some(BoardView {
        id,
        name: value
            .get("name")
            .and_then(text_of)
            .unwrap_or_else(|| "View".into()),
        kind,
        filter,
    })
}

/// A board's views from a `boards { views }` answer, in monday's order.
pub fn parse_views(board: &Value) -> Vec<BoardView> {
    board
        .get("views")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(parse_view)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::{Column, Group, PeopleCell, Provider, StatusCell, StatusOption};
    use serde_json::json;

    fn schema() -> BoardSchema {
        let option = |label: &str| StatusOption {
            label: label.into(),
            color: None,
            done: label == "Done",
        };
        BoardSchema {
            id: "1".into(),
            name: "Tasks".into(),
            columns: vec![
                Column {
                    id: "status".into(),
                    title: "Status".into(),
                    kind: "status".into(),
                },
                Column {
                    id: "person".into(),
                    title: "Owner".into(),
                    kind: "people".into(),
                },
                Column {
                    id: "sp".into(),
                    title: "Points".into(),
                    kind: "numbers".into(),
                },
                Column {
                    id: "due".into(),
                    title: "Due".into(),
                    kind: "date".into(),
                },
                Column {
                    id: "type".into(),
                    title: "Type".into(),
                    kind: "dropdown".into(),
                },
                Column {
                    id: "text".into(),
                    title: "Notes".into(),
                    kind: "text".into(),
                },
            ],
            statuses: vec![(
                "status".into(),
                vec![option("Working on it"), option("Done"), option("Stuck")],
            )],
            status_ids: vec![(
                "status".into(),
                vec![
                    ("0".into(), "Working on it".into()),
                    ("1".into(), "Done".into()),
                    ("2".into(), "Stuck".into()),
                ],
            )],
            ..Default::default()
        }
    }

    fn item(id: &str, status: Option<&str>, people: &[&str], group: &str) -> WorkItem {
        WorkItem {
            provider: Provider::Monday,
            id: id.into(),
            board_id: "1".into(),
            title: format!("Item {id}"),
            url: String::new(),
            group: Some(Group {
                id: group.into(),
                title: group.into(),
                color: None,
            }),
            statuses: status
                .map(|label| StatusCell {
                    column: "status".into(),
                    label: label.into(),
                    color: None,
                })
                .into_iter()
                .collect(),
            people: vec![PeopleCell {
                column: "person".into(),
                people: people.iter().map(|p| p.to_string()).collect(),
                names: people.iter().map(|p| format!("User {p}")).collect(),
            }],
            updated_at: None,
            cells: Vec::new(),
        }
    }

    /// A `views` answer as monday.com 2026-10 sends it: a typed filter, a
    /// filter kept in `settings_str`, and a form that shows no items.
    fn answer() -> Value {
        json!({ "views": [
            { "id": "11", "name": "My work", "type": "FeatureBoardView",
              "filter": { "operator": "and", "rules": [
                  { "column_id": "person", "compare_value": ["assigned_to_me"], "operator": "any_of" },
                  { "column_id": "status", "compare_value": [1], "operator": "not_any_of" }
              ] },
              "settings_str": "{}" },
            { "id": "12", "name": "Kanban", "type": "KanbanBoardView", "filter": null,
              "settings_str": "{\"group_by\":\"status\",\"group_ids\":[\"topics\"]}" },
            { "id": "13", "name": "Stuck or empty", "type": "TableBoardView",
              "settings_str": "{\"filter\":{\"operator\":\"or\",\"rules\":[{\"column_id\":\"status\",\"compare_value\":[2],\"operator\":\"any_of\"},{\"column_id\":\"status\",\"compare_value\":[],\"operator\":\"is_empty\"}]}}" },
            { "id": "14", "name": "Request form", "type": "FormBoardView", "settings_str": "{}" },
            { "id": "15", "name": "This week", "type": "TableBoardView",
              "filter": { "rules": [
                  { "column_id": "due", "compare_value": ["TODAY"], "operator": "within_the_next" },
                  { "column_id": "person", "compare_value": ["person-42"], "operator": "any_of" }
              ] } },
            { "id": "16", "name": "Legacy", "type": "table",
              "settings_str": "{\"filters\":{\"status\":[0,2]},\"term\":\"login\"}" }
        ] })
    }

    #[test]
    fn views_parse_with_their_kind_and_filter() {
        let views = parse_views(&answer());
        let names: Vec<&str> = views.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(
            names,
            ["My work", "Kanban", "Stuck or empty", "This week", "Legacy"],
            "the form shows no items"
        );
        assert_eq!(views[0].kind, ViewKind::Table);
        assert_eq!(views[1].kind, ViewKind::Kanban);
        assert_eq!(views[0].filter.rules.len(), 2);
        assert_eq!(views[0].filter.rules[1].op, Op::NotAnyOf);
        assert_eq!(views[0].filter.rules[1].values, ["1"]);
        assert_eq!(views[1].filter.groups, ["topics"]);
        assert_eq!(views[2].filter.join, Join::Or);
        assert_eq!(views[4].filter.text.as_deref(), Some("login"));
        // Round trip through the cache.
        let back: Vec<BoardView> =
            serde_json::from_str(&serde_json::to_string(&views).unwrap()).unwrap();
        assert_eq!(back, views);
    }

    #[test]
    fn people_and_status_rules_match_locally() {
        let schema = schema();
        let views = parse_views(&answer());
        let mine = &views[0].filter;
        assert!(!mine.partial(&schema));
        assert!(mine.matches(
            &item("1", Some("Working on it"), &["7"], "g"),
            &schema,
            Some("7")
        ));
        assert!(
            !mine.matches(&item("2", Some("Done"), &["7"], "g"), &schema, Some("7")),
            "done is out"
        );
        assert!(
            !mine.matches(&item("3", Some("Stuck"), &["8"], "g"), &schema, Some("7")),
            "not mine"
        );
        assert!(
            !mine.matches(&item("1", None, &["7"], "g"), &schema, None),
            "no account"
        );

        let stuck = &views[2].filter;
        assert!(stuck.matches(&item("4", Some("Stuck"), &[], "g"), &schema, None));
        assert!(stuck.matches(&item("5", None, &[], "g"), &schema, None));
        assert!(!stuck.matches(&item("6", Some("Done"), &[], "g"), &schema, None));

        let kanban = &views[1].filter;
        assert!(kanban.matches(&item("7", None, &[], "topics"), &schema, None));
        assert!(!kanban.matches(&item("8", None, &[], "new_group"), &schema, None));
    }

    #[test]
    fn rules_it_cannot_translate_are_skipped_and_flagged() {
        let schema = schema();
        let views = parse_views(&answer());
        let week = &views[3].filter;
        assert!(week.partial(&schema), "relative dates stay on monday.com");
        // The person rule still applies.
        assert!(week.matches(&item("1", None, &["42"], "g"), &schema, None));
        assert!(!week.matches(&item("2", None, &["7"], "g"), &schema, None));

        let legacy = &views[4].filter;
        assert!(!legacy.partial(&schema));
        let mut hit = item("3", Some("Stuck"), &[], "g");
        hit.title = "Fix login redirect".into();
        assert!(legacy.matches(&hit, &schema, None));
        hit.title = "Export".into();
        assert!(
            !legacy.matches(&hit, &schema, None),
            "the search narrows too"
        );

        // An unknown dropdown id cannot be read without the dropdown's labels.
        let dropdown = ViewFilter {
            rules: vec![Rule {
                column: "type".into(),
                op: Op::AnyOf,
                values: vec!["3".into()],
            }],
            ..Default::default()
        };
        assert!(dropdown.partial(&schema));
        assert!(dropdown.matches(&item("1", None, &[], "g"), &schema, None));
    }

    #[test]
    fn dropdown_ids_match_through_the_columns_labels() {
        let mut schema = schema();
        schema.dropdown_ids = vec![(
            "type".into(),
            vec![
                ("1".into(), "Genesis".into()),
                ("2".into(), "Sentinel".into()),
            ],
        )];
        let with = |id: &str, labels: &str| {
            let mut it = item(id, None, &[], "g");
            if !labels.is_empty() {
                it.cells.push(crate::integrations::Cell {
                    column: "type".into(),
                    kind: "dropdown".into(),
                    text: labels.into(),
                    ids: Vec::new(),
                });
            }
            it
        };
        let rule = |op: Op| ViewFilter {
            rules: vec![Rule {
                column: "type".into(),
                op,
                values: vec!["1".into()],
            }],
            ..Default::default()
        };

        let team = rule(Op::AnyOf);
        assert!(!team.partial(&schema));
        assert!(team.matches(&with("1", "Genesis"), &schema, None));
        assert!(team.matches(&with("2", "Sentinel, Genesis"), &schema, None));
        assert!(!team.matches(&with("3", "Sentinel"), &schema, None));
        assert!(!team.matches(&with("4", ""), &schema, None));

        let others = rule(Op::NotAnyOf);
        assert!(!others.partial(&schema));
        assert!(!others.matches(&with("1", "Genesis"), &schema, None));
        assert!(others.matches(&with("3", "Sentinel"), &schema, None));
    }

    #[test]
    fn numbers_and_dates_compare() {
        let schema = schema();
        let filter = ViewFilter {
            rules: vec![
                Rule {
                    column: "sp".into(),
                    op: Op::GreaterThan,
                    values: vec!["2".into()],
                },
                Rule {
                    column: "due".into(),
                    op: Op::Between,
                    values: vec!["2026-12-01".into(), "2026-12-15".into()],
                },
            ],
            ..Default::default()
        };
        assert!(!filter.partial(&schema));
        let mut it = item("1", None, &[], "g");
        it.cells = vec![
            crate::integrations::Cell {
                column: "sp".into(),
                kind: "numbers".into(),
                text: "3".into(),
                ids: vec![],
            },
            crate::integrations::Cell {
                column: "due".into(),
                kind: "date".into(),
                text: "2026-12-05".into(),
                ids: vec![],
            },
        ];
        assert!(filter.matches(&it, &schema, None));
        it.cells[0].text = "1".into();
        assert!(!filter.matches(&it, &schema, None));
    }
}
