//! Sprints on monday.com and the Sprint board's view model.
//!
//! Teams keep sprints in one of two shapes ([`SprintSource`]); both become
//! a list of [`Sprint`]s, and a sprint's items become a [`SprintBoard`]:
//! lanes by status label, [`Card`]s and a [`Summary`].
//!
//! The pure parts (name pattern, detection, view model) take `today` so
//! tests pin it. The fetching parts ([`load`], [`list_sprints`],
//! [`sprint_items`], [`backlog_items`], [`move_to_sprint`]) go through the
//! shared [`Cache`]: a fresh board is never asked for twice, and a failed
//! request falls back to what was last fetched.
use super::{
    monday::Monday, roles::words, BoardRoles, BoardSchema, BoardSnapshot, Cache, Container, Group,
    MondayBinding, Role, StatusCell, StatusKey, StatusOption, Tracker, TrackerError, WorkItem,
};
use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;

/// How long the board list counts as fresh (new sprint boards appear every
/// sprint, so not longer).
pub const BOARDS_FRESH_MS: u64 = 60 * 60 * 1000;

/// Where a team keeps its sprints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SprintSource {
    /// monday dev: a Sprints board (one item per sprint) and a Tasks board
    /// whose `sprint_column` (`board_relation`) links each task to a sprint.
    DevBoards {
        sprints_board: String,
        tasks_board: String,
        sprint_column: String,
    },
    /// One board per sprint, named like `Sprint 14 (16/11 - 30/11)`.
    BoardPerSprint {
        /// The sprint boards. Empty: every board whose name matches the
        /// pattern (in `workspace` when set), so new sprints show up by themselves.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        boards: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace: Option<String>,
        /// Where cards wait for a sprint (e.g. `Sprint-Ready`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backlog_board: Option<String>,
    },
}

impl SprintSource {
    /// The board backlog cards live on, if any.
    pub fn backlog_board(&self) -> Option<&str> {
        match self {
            SprintSource::DevBoards { tasks_board, .. } => Some(tasks_board),
            SprintSource::BoardPerSprint { backlog_board, .. } => backlog_board.as_deref(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SprintState {
    Planned,
    Active,
    Completed,
}

impl SprintState {
    pub fn label(self) -> &'static str {
        match self {
            SprintState::Planned => "Planned",
            SprintState::Active => "Active",
            SprintState::Completed => "Completed",
        }
    }

    /// By dates alone: running today, over, or ahead (or undated).
    pub fn from_dates(start: Option<NaiveDate>, end: Option<NaiveDate>, today: NaiveDate) -> Self {
        match (start, end) {
            (_, Some(end)) if end < today => SprintState::Completed,
            (Some(start), _) if start <= today && end.is_some() => SprintState::Active,
            (Some(start), None) if start <= today => SprintState::Active,
            _ => SprintState::Planned,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sprint {
    /// The sprint item (dev boards) or the sprint's board.
    pub id: String,
    pub name: String,
    /// The board the sprint is an item of (dev boards) or is (one per sprint).
    pub board_id: String,
    /// `14` in "Sprint 14 (…)".
    pub number: Option<u32>,
    pub start: Option<NaiveDate>,
    pub end: Option<NaiveDate>,
    pub state: SprintState,
    pub goal: Option<String>,
}

impl Sprint {
    /// Days from `today` to the last day, counting today: 1 on the last day,
    /// 0 once over; `None` without an end.
    pub fn days_left(&self, today: NaiveDate) -> Option<i64> {
        let end = self.end?;
        Some(((end - today).num_days() + 1).max(0))
    }
}

/// A sprint name's number and dates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SprintName {
    pub number: Option<u32>,
    pub start: NaiveDate,
    pub end: NaiveDate,
}

/// Reads `Sprint 14 (16/11 - 30/11)`: dates `d/m` (or `d.m`), an optional
/// year (`16/11/2026`, `16/11/26`), `-`, `–` or `—` between. Without a year,
/// the year is the one that puts the range closest to `today`; a range whose
/// end comes before its start crosses into the next year.
pub fn parse_sprint_name(name: &str, today: NaiveDate) -> Option<SprintName> {
    static SPRINT: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"(?i)\bsprint\b(?:\s*#?\s*(\d+)\b)?").unwrap());
    static RANGE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r"(\d{1,2})[./](\d{1,2})(?:[./](\d{4}|\d{2}))?\s*[-–—]\s*(\d{1,2})[./](\d{1,2})(?:[./](\d{4}|\d{2}))?",
        )
        .unwrap()
    });
    let sprint = SPRINT.captures(name)?;
    let number = sprint.get(1).and_then(|m| m.as_str().parse().ok());
    let range = RANGE.captures(name)?;
    let num = |i: usize| range.get(i).and_then(|m| m.as_str().parse::<u32>().ok());
    let year = |i: usize| {
        range.get(i).and_then(|m| {
            let y: i32 = m.as_str().parse().ok()?;
            Some(if m.as_str().len() == 2 { 2000 + y } else { y })
        })
    };
    let (sd, sm, ed, em) = (num(1)?, num(2)?, num(4)?, num(5)?);
    let crosses = (em, ed) < (sm, sd);
    let at = |start_year: i32, end_year: i32| -> Option<(NaiveDate, NaiveDate)> {
        let start = NaiveDate::from_ymd_opt(start_year, sm, sd)?;
        let end = NaiveDate::from_ymd_opt(end_year, em, ed)?;
        (start <= end).then_some((start, end))
    };
    let (start, end) = match (year(3), year(6)) {
        (Some(sy), Some(ey)) => at(sy, ey)?,
        (Some(sy), None) => at(sy, sy + i32::from(crosses))?,
        (None, Some(ey)) => at(ey - i32::from(crosses), ey)?,
        (None, None) => {
            let y = today.year();
            [y, y - 1, y + 1]
                .into_iter()
                .filter_map(|sy| at(sy, sy + i32::from(crosses)))
                .min_by_key(|(start, end)| distance(*start, *end, today))?
        }
    };
    Some(SprintName { number, start, end })
}

/// Days from `today` to the range; 0 inside it.
fn distance(start: NaiveDate, end: NaiveDate, today: NaiveDate) -> i64 {
    if today < start {
        (start - today).num_days()
    } else if today > end {
        (today - end).num_days()
    } else {
        0
    }
}

/// A sprint for a board named like a sprint.
pub fn sprint_of_board(board: &Container, today: NaiveDate) -> Option<Sprint> {
    let parsed = parse_sprint_name(&board.name, today)?;
    Some(Sprint {
        id: board.id.clone(),
        name: board.name.clone(),
        board_id: board.id.clone(),
        number: parsed.number,
        start: Some(parsed.start),
        end: Some(parsed.end),
        state: SprintState::from_dates(Some(parsed.start), Some(parsed.end), today),
        goal: None,
    })
}

/// Sprints of a one-board-per-sprint team: `boards` when given, else every
/// board named like a sprint (in `workspace` when set). Oldest first.
pub fn per_board_sprints(
    all: &[Container],
    boards: &[String],
    workspace: Option<&str>,
    today: NaiveDate,
) -> Vec<Sprint> {
    let mut sprints: Vec<Sprint> = if boards.is_empty() {
        all.iter()
            .filter(|b| workspace.is_none_or(|w| b.workspace.as_deref() == Some(w)))
            .filter_map(|b| sprint_of_board(b, today))
            .collect()
    } else {
        boards
            .iter()
            .map(|id| {
                let board = all.iter().find(|b| &b.id == id);
                let name = board.map(|b| b.name.clone()).unwrap_or_else(|| id.clone());
                board
                    .and_then(|b| sprint_of_board(b, today))
                    .unwrap_or(Sprint {
                        id: id.clone(),
                        name,
                        board_id: id.clone(),
                        number: None,
                        start: None,
                        end: None,
                        state: SprintState::Planned,
                        goal: None,
                    })
            })
            .collect()
    };
    sort_sprints(&mut sprints);
    sprints
}

/// Oldest first; undated ones last.
pub fn sort_sprints(sprints: &mut [Sprint]) {
    sprints.sort_by_key(|s| (s.start.is_none(), s.start, s.number, s.name.clone()));
}

/// Sprints of monday dev's Sprints board: one per item. Dates come from the
/// timeline (or start/due dates, or the name), the state from the
/// completed and active columns, else the dates.
pub fn dev_sprints(snapshot: &BoardSnapshot, roles: &BoardRoles, today: NaiveDate) -> Vec<Sprint> {
    let mut sprints: Vec<Sprint> = snapshot
        .items
        .iter()
        .map(|item| {
            let cell = |role: Role| roles.get(role).and_then(|c| item.cell(c));
            let (mut start, mut end) = match cell(Role::Timeline).and_then(|c| c.range()) {
                Some((from, to)) => (Some(from), Some(to)),
                None => (
                    cell(Role::Start).and_then(|c| c.date()),
                    cell(Role::Due).and_then(|c| c.date()),
                ),
            };
            let parsed = parse_sprint_name(&item.title, today);
            if start.is_none() && end.is_none() {
                start = parsed.map(|p| p.start);
                end = parsed.map(|p| p.end);
            }
            let flag = |role: Role, words_like: &[&str]| {
                let Some(column) = roles.get(role) else {
                    return false;
                };
                if let Some(cell) = item.cell(column) {
                    return cell.checked();
                }
                item.status(Some(column)).is_some_and(|s| {
                    let label = words(&s.label);
                    words_like.iter().any(|w| label.iter().any(|l| l == w))
                })
            };
            let state = if flag(
                Role::Completed,
                &["done", "completed", "complete", "closed"],
            ) {
                SprintState::Completed
            } else if flag(Role::Active, &["active", "current", "running"]) {
                SprintState::Active
            } else {
                SprintState::from_dates(start, end, today)
            };
            Sprint {
                id: item.id.clone(),
                name: item.title.clone(),
                board_id: snapshot.schema.id.clone(),
                number: parsed
                    .and_then(|p| p.number)
                    .or_else(|| words(&item.title).iter().find_map(|w| w.parse().ok())),
                start,
                end,
                state,
                goal: cell(Role::Goal)
                    .map(|c| c.text.clone())
                    .filter(|t| !t.is_empty()),
            }
        })
        .collect();
    sort_sprints(&mut sprints);
    sprints
}

/// The sprint to open: an active one (the latest started), else the next
/// planned one, else the last completed one.
pub fn active_sprint(sprints: &[Sprint], today: NaiveDate) -> Option<&Sprint> {
    let active = sprints
        .iter()
        .filter(|s| s.state == SprintState::Active)
        .max_by_key(|s| s.start);
    let next = || {
        sprints
            .iter()
            .filter(|s| s.state == SprintState::Planned)
            .min_by_key(|s| {
                (
                    s.start.is_none(),
                    s.start.map(|d| (d - today).num_days().abs()),
                )
            })
    };
    let last = || {
        sprints
            .iter()
            .filter(|s| s.state == SprintState::Completed)
            .max_by_key(|s| s.end)
    };
    active.or_else(next).or_else(last)
}

/// A board that holds cards waiting for a sprint: `Sprint-Ready`, `Backlog`, ...
pub fn looks_like_backlog(name: &str) -> bool {
    let w = words(name);
    let has = |x: &str| w.iter().any(|y| y == x);
    has("backlog") || (has("sprint") && has("ready")) || has("ready")
}

/// Finds how a team keeps sprints from the board list and the schemas at
/// hand. `bound` (the project's board) decides when both shapes exist.
pub fn detect_source(
    boards: &[Container],
    schemas: &[BoardSchema],
    bound: Option<&str>,
    today: NaiveDate,
) -> Option<SprintSource> {
    let workspace_of = |id: &str| {
        boards
            .iter()
            .find(|b| b.id == id)
            .and_then(|b| b.workspace.clone())
    };
    let name_of = |id: &str| {
        boards
            .iter()
            .find(|b| b.id == id)
            .map(|b| b.name.clone())
            .or_else(|| schemas.iter().find(|s| s.id == id).map(|s| s.name.clone()))
    };
    // monday dev: a board with a sprint link, and the board it links to.
    let mut dev = Vec::new();
    for schema in schemas {
        let roles = BoardRoles::detect(schema);
        let Some(column) = roles.get(Role::Sprint) else {
            continue;
        };
        let linked = schema.relation_boards(column);
        let sprints_board = linked
            .iter()
            .find(|id| name_of(id).is_some_and(|n| words(&n).iter().any(|w| w.starts_with("sprint"))))
            .or(linked.first())
            .cloned()
            .or_else(|| {
                let workspace = workspace_of(&schema.id);
                boards
                    .iter()
                    .filter(|b| b.id != schema.id && b.workspace == workspace)
                    .find(|b| matches!(words(&b.name).as_slice(), [w] if w == "sprints" || w == "sprint"))
                    .map(|b| b.id.clone())
            });
        if let Some(sprints_board) = sprints_board {
            dev.push(SprintSource::DevBoards {
                sprints_board,
                tasks_board: schema.id.clone(),
                sprint_column: column.to_owned(),
            });
        }
    }
    // One board per sprint: the family of boards named like sprints.
    let family: Vec<&Container> = boards
        .iter()
        .filter(|b| parse_sprint_name(&b.name, today).is_some())
        .collect();
    let workspace = bound
        .filter(|id| {
            family.iter().any(|b| b.id == *id)
                || boards
                    .iter()
                    .any(|b| b.id == *id && looks_like_backlog(&b.name))
        })
        .and_then(workspace_of)
        .or_else(|| {
            // The workspace with the most sprint boards.
            let mut counts: Vec<(Option<String>, usize)> = Vec::new();
            for board in &family {
                match counts.iter_mut().find(|(w, _)| *w == board.workspace) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((board.workspace.clone(), 1)),
                }
            }
            counts
                .into_iter()
                .max_by_key(|(_, n)| *n)
                .and_then(|(w, _)| w)
        });
    let per_board = (!family.is_empty()).then(|| {
        let backlog_board = boards
            .iter()
            .filter(|b| workspace.is_none() || b.workspace == workspace)
            .filter(|b| parse_sprint_name(&b.name, today).is_none())
            .find(|b| looks_like_backlog(&b.name))
            .map(|b| b.id.clone());
        SprintSource::BoardPerSprint {
            boards: Vec::new(),
            workspace: workspace.clone(),
            backlog_board,
        }
    });
    let bound_in = |source: &SprintSource| {
        let Some(bound) = bound else { return false };
        match source {
            SprintSource::DevBoards {
                sprints_board,
                tasks_board,
                ..
            } => bound == sprints_board || bound == tasks_board,
            SprintSource::BoardPerSprint { backlog_board, .. } => {
                backlog_board.as_deref() == Some(bound) || family.iter().any(|b| b.id == bound)
            }
        }
    };
    if let Some(found) = dev.iter().find(|s| bound_in(s)) {
        return Some(found.clone());
    }
    if per_board.as_ref().is_some_and(bound_in) {
        return per_board;
    }
    per_board.or_else(|| dev.into_iter().next())
}

// ---------------------------------------------------------------------------
// The view model.

/// A label with its color (a priority, a status).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub label: String,
    pub color: Option<String>,
}

/// An item as a card on the Sprint board.
#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub id: String,
    pub board_id: String,
    pub title: String,
    pub url: String,
    pub group: Option<Group>,
    /// The status column's cell; `None` is "No status".
    pub status: Option<StatusCell>,
    pub done: bool,
    pub priority: Option<Tag>,
    /// The people column's names (teams included) and user ids.
    pub people: Vec<String>,
    pub people_ids: Vec<String>,
    pub points: Option<f64>,
    pub start: Option<NaiveDate>,
    pub due: Option<NaiveDate>,
    /// Type, epic and module labels (dropdown labels or linked names).
    pub kind: Vec<String>,
    pub epic: Vec<String>,
    pub module: Vec<String>,
    /// The sprint items the card links to (dev boards) and their names.
    pub sprint_ids: Vec<String>,
    pub sprint_name: Option<String>,
    pub subitems: usize,
    pub updated_at: Option<String>,
}

impl Card {
    pub fn from_item(
        item: &WorkItem,
        schema: &BoardSchema,
        roles: &BoardRoles,
        done_label: Option<&str>,
    ) -> Card {
        let cell = |role: Role| roles.get(role).and_then(|c| item.cell(c));
        let labels = |role: Role| -> Vec<String> {
            match roles.get(role) {
                Some(column) => match item.cell(column) {
                    Some(cell) => cell.labels().into_iter().map(str::to_owned).collect(),
                    None => item
                        .status(Some(column))
                        .map(|s| vec![s.label.clone()])
                        .unwrap_or_default(),
                },
                None => Vec::new(),
            }
        };
        let status = roles
            .get(Role::Status)
            .and_then(|c| item.status(Some(c)))
            .cloned();
        let done = status
            .as_ref()
            .is_some_and(|s| is_done(&s.label, schema.status_options(&s.column), done_label));
        let priority = roles.get(Role::Priority).and_then(|column| {
            if let Some(s) = item.status(Some(column)) {
                return Some(Tag {
                    label: s.label.clone(),
                    color: s.color.clone(),
                });
            }
            item.cell(column).map(|c| Tag {
                label: c.text.clone(),
                color: None,
            })
        });
        let people = item.people_in(roles.get(Role::People));
        let sprint = cell(Role::Sprint);
        Card {
            id: item.id.clone(),
            board_id: item.board_id.clone(),
            title: item.title.clone(),
            url: item.url.clone(),
            group: item.group.clone(),
            status,
            done,
            priority,
            people: people.map(|p| p.names.clone()).unwrap_or_default(),
            people_ids: people.map(|p| p.people.clone()).unwrap_or_default(),
            points: cell(Role::Points).and_then(|c| c.number()),
            start: cell(Role::Start).and_then(|c| c.date()),
            due: cell(Role::Due).and_then(|c| c.date()),
            kind: labels(Role::Type),
            epic: labels(Role::Epic),
            module: labels(Role::Module),
            sprint_ids: sprint.map(|c| c.ids.clone()).unwrap_or_default(),
            sprint_name: sprint.map(|c| c.text.clone()).filter(|t| !t.is_empty()),
            subitems: item.subitem_count(),
            updated_at: item.updated_at.clone(),
        }
    }

    /// Past its due date and not done.
    pub fn overdue(&self, today: NaiveDate) -> bool {
        !self.done && self.due.is_some_and(|due| due < today)
    }
}

/// Whether a status label means done: the labels monday flags done, plus
/// the binding's Done label; with neither, a label named done or completed.
pub fn is_done(label: &str, options: &[StatusOption], binding_done: Option<&str>) -> bool {
    let flagged = options.iter().any(|o| o.done);
    if flagged || binding_done.is_some() {
        return options
            .iter()
            .any(|o| o.done && o.label.eq_ignore_ascii_case(label))
            || binding_done.is_some_and(|d| d.eq_ignore_ascii_case(label));
    }
    matches!(
        words(label).join(" ").as_str(),
        "done" | "completed" | "complete" | "finished"
    )
}

/// Where a status label sits in a usual workflow, for boards whose label
/// order monday.com did not state: not started and backlog, to do, in
/// progress, review and test, stuck and blocked, done; unknown labels
/// between to do and in progress.
pub fn workflow_rank(label: &str, done: bool) -> u8 {
    if done {
        return 6;
    }
    let w = words(label);
    let has = |list: &[&str]| w.iter().any(|x| list.contains(&x.as_str()));
    let text = w.join(" ");
    if text.contains("not started") || has(&["backlog", "new", "icebox", "open", "idea", "ideas"]) {
        0
    } else if has(&[
        "stuck",
        "blocked",
        "blocker",
        "waiting",
        "hold",
        "paused",
        "impediment",
    ]) {
        5
    } else if has(&[
        "review",
        "test",
        "testing",
        "qa",
        "verify",
        "verification",
        "uat",
        "staging",
        "pr",
    ]) {
        4
    } else if text.contains("to do") || has(&["todo", "ready", "planned", "next", "selected"]) {
        1
    } else if text.contains("working on it")
        || has(&[
            "progress",
            "doing",
            "working",
            "development",
            "dev",
            "active",
            "started",
        ])
    {
        3
    } else if matches!(
        text.as_str(),
        "done" | "completed" | "complete" | "finished" | "closed" | "released" | "merged"
    ) {
        6
    } else {
        2
    }
}

/// One kanban column: a status label, or "No status".
#[derive(Clone, Debug, PartialEq)]
pub struct Lane {
    /// The label; `None` is the "No status" lane.
    pub label: Option<String>,
    pub color: Option<String>,
    pub done: bool,
    pub cards: Vec<Card>,
}

impl Lane {
    pub fn title(&self) -> &str {
        self.label.as_deref().unwrap_or("No status")
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    pub cards: usize,
    pub done: usize,
    pub points_total: f64,
    pub points_done: f64,
    /// See [`Sprint::days_left`].
    pub days_left: Option<i64>,
    /// 0.0–1.0: by points when cards have points, else by count.
    pub progress: f32,
}

/// A sprint's items as the Sprint board shows them.
#[derive(Clone, Debug, PartialEq)]
pub struct SprintBoard {
    pub sprint: Option<Sprint>,
    /// The board the cards are on (the sprint's board, or the Tasks board).
    pub board_id: String,
    pub roles: BoardRoles,
    /// The lanes' column; dragging a card between lanes sets it.
    pub status_column: Option<String>,
    /// The status labels in board order, then labels only cards use, then "No status".
    pub lanes: Vec<Lane>,
    pub summary: Summary,
    /// More items exist than were fetched.
    pub truncated: bool,
    pub fetched_at: u64,
}

impl SprintBoard {
    /// Lanes, cards and summary for `items` of the board `schema` describes.
    /// `done_label` is the binding's Done label ([`MondayBinding::label_for`]).
    pub fn build(
        schema: &BoardSchema,
        roles: &BoardRoles,
        items: &[WorkItem],
        sprint: Option<Sprint>,
        done_label: Option<&str>,
        today: NaiveDate,
    ) -> Self {
        let status_column = roles.get(Role::Status).map(str::to_owned);
        let options = status_column
            .as_deref()
            .map(|c| schema.status_options(c))
            .unwrap_or_default();
        let mut lanes: Vec<Lane> = options
            .iter()
            .map(|o| Lane {
                label: Some(o.label.clone()),
                color: o.color.clone(),
                done: is_done(&o.label, options, done_label),
                cards: Vec::new(),
            })
            .collect();
        let mut none = Lane {
            label: None,
            color: None,
            done: false,
            cards: Vec::new(),
        };
        let mut summary = Summary::default();
        for item in items {
            let card = Card::from_item(item, schema, roles, done_label);
            summary.cards += 1;
            let points = card.points.unwrap_or(0.0);
            summary.points_total += points;
            if card.done {
                summary.done += 1;
                summary.points_done += points;
            }
            match &card.status {
                Some(status) => {
                    match lanes
                        .iter_mut()
                        .find(|l| l.label.as_deref() == Some(status.label.as_str()))
                    {
                        Some(lane) => lane.cards.push(card),
                        None => lanes.push(Lane {
                            label: Some(status.label.clone()),
                            color: status.color.clone(),
                            done: card.done,
                            cards: vec![card],
                        }),
                    }
                }
                None => none.cards.push(card),
            }
        }
        // monday's own order when it stated one, else a usual workflow.
        let stated = status_column
            .as_deref()
            .is_some_and(|c| schema.status_order.iter().any(|o| o == c));
        if !stated {
            lanes.sort_by_key(|l| workflow_rank(l.label.as_deref().unwrap_or(""), l.done));
        }
        lanes.push(none);
        summary.days_left = sprint.as_ref().and_then(|s| s.days_left(today));
        summary.progress = if summary.points_total > 0.0 {
            (summary.points_done / summary.points_total) as f32
        } else if summary.cards > 0 {
            summary.done as f32 / summary.cards as f32
        } else {
            0.0
        };
        SprintBoard {
            sprint,
            board_id: schema.id.clone(),
            roles: roles.clone(),
            status_column,
            lanes,
            summary,
            truncated: false,
            fetched_at: 0,
        }
    }

    pub fn card(&self, id: &str) -> Option<&Card> {
        self.lanes
            .iter()
            .flat_map(|l| &l.cards)
            .find(|c| c.id == id)
    }

    pub fn cards(&self) -> impl Iterator<Item = &Card> {
        self.lanes.iter().flat_map(|l| &l.cards)
    }
}

// ---------------------------------------------------------------------------
// Fetching, through the cache.

/// The boards the user can see; from the cache while it is fresh. A failed
/// request falls back to the last list.
pub fn board_list(
    client: &Monday,
    cache: &Cache,
    refresh: bool,
) -> Result<Vec<Container>, TrackerError> {
    let cached = cache.boards();
    let fresh = cache
        .boards_age_ms()
        .is_some_and(|age| age < BOARDS_FRESH_MS);
    if let (Some(boards), true, false) = (&cached, fresh, refresh) {
        return Ok(boards.clone());
    }
    match client.boards() {
        Ok(boards) => {
            let _ = cache.save_boards(&boards);
            Ok(boards)
        }
        Err(error) => cached.ok_or(error),
    }
}

/// A board's items; from the cache while fresh (see [`super::cache::FRESH_MS`]).
pub fn board_snapshot(
    client: &Monday,
    cache: &Cache,
    board: &str,
    refresh: bool,
) -> Result<BoardSnapshot, TrackerError> {
    let cached = cache.board(board);
    if let Some(snapshot) = cached
        .as_ref()
        .filter(|s| !refresh && s.is_fresh(crate::time::now_ms()))
    {
        return Ok(snapshot.clone());
    }
    match client.board(board) {
        Ok(mut snapshot) => {
            // The views travel with the schema. They seldom change: asked
            // once, then on an explicit refresh; a refusal keeps the last.
            let known = cached.and_then(|c| c.schema.views);
            snapshot.schema.views = match known {
                Some(views) if !refresh => Some(views),
                known => client.views(board).ok().or(known),
            };
            let _ = cache.save_board(&snapshot);
            Ok(snapshot)
        }
        Err(error) => cached.ok_or(error),
    }
}

/// A board's schema: the cached snapshot's, else one cheap request.
pub fn board_schema(
    client: &Monday,
    cache: &Cache,
    board: &str,
) -> Result<BoardSchema, TrackerError> {
    match cache.board(board) {
        Some(snapshot) => Ok(snapshot.schema),
        None => client.schema(board),
    }
}

/// The binding's sprint source, else the detected one. Detection reads the
/// board list and the schemas of the bound board, the extra boards and up to
/// four boards named like task boards.
pub fn resolve_source(
    client: &Monday,
    cache: &Cache,
    binding: &MondayBinding,
    today: NaiveDate,
) -> Result<Option<SprintSource>, TrackerError> {
    if let Some(source) = &binding.sprint_source {
        return Ok(Some(source.clone()));
    }
    let boards = board_list(client, cache, false)?;
    let mut ids: Vec<String> = Vec::new();
    ids.push(binding.board.clone());
    ids.extend(binding.extra_boards.iter().cloned());
    ids.extend(
        boards
            .iter()
            .filter(|b| {
                let w = words(&b.name);
                w.iter()
                    .any(|x| x == "tasks" || x == "task" || x == "backlog")
            })
            .take(4)
            .map(|b| b.id.clone()),
    );
    let mut seen = std::collections::HashSet::new();
    ids.retain(|id| !id.is_empty() && seen.insert(id.clone()));
    let schemas: Vec<BoardSchema> = ids
        .iter()
        .filter_map(|id| board_schema(client, cache, id).ok())
        .collect();
    Ok(detect_source(
        &boards,
        &schemas,
        Some(&binding.board),
        today,
    ))
}

/// The source's sprints, oldest first.
pub fn list_sprints(
    client: &Monday,
    cache: &Cache,
    binding: &MondayBinding,
    source: &SprintSource,
    refresh: bool,
    today: NaiveDate,
) -> Result<Vec<Sprint>, TrackerError> {
    match source {
        SprintSource::DevBoards { sprints_board, .. } => {
            let snapshot = board_snapshot(client, cache, sprints_board, refresh)?;
            let roles = binding.roles_for(&snapshot.schema);
            Ok(dev_sprints(&snapshot, &roles, today))
        }
        SprintSource::BoardPerSprint {
            boards, workspace, ..
        } => {
            let all = board_list(client, cache, refresh)?;
            Ok(per_board_sprints(&all, boards, workspace.as_deref(), today))
        }
    }
}

/// A sprint's items: the sprint's board, or the Tasks board's items linked
/// to the sprint (filtered here: one cached fetch serves every sprint).
pub fn sprint_items(
    client: &Monday,
    cache: &Cache,
    source: &SprintSource,
    sprint: &Sprint,
    refresh: bool,
) -> Result<BoardSnapshot, TrackerError> {
    match source {
        SprintSource::DevBoards {
            tasks_board,
            sprint_column,
            ..
        } => {
            let mut snapshot = board_snapshot(client, cache, tasks_board, refresh)?;
            snapshot.items.retain(|item| {
                item.cell(sprint_column)
                    .is_some_and(|c| c.ids.contains(&sprint.id))
            });
            Ok(snapshot)
        }
        SprintSource::BoardPerSprint { .. } => {
            board_snapshot(client, cache, &sprint.board_id, refresh)
        }
    }
}

/// Cards waiting for a sprint: the backlog board's items, or the Tasks
/// board's items linked to no sprint. `None` without a backlog board.
pub fn backlog_items(
    client: &Monday,
    cache: &Cache,
    source: &SprintSource,
    refresh: bool,
) -> Result<Option<BoardSnapshot>, TrackerError> {
    match source {
        SprintSource::DevBoards {
            tasks_board,
            sprint_column,
            ..
        } => {
            let mut snapshot = board_snapshot(client, cache, tasks_board, refresh)?;
            snapshot
                .items
                .retain(|item| item.cell(sprint_column).is_none_or(|c| c.ids.is_empty()));
            Ok(Some(snapshot))
        }
        SprintSource::BoardPerSprint { backlog_board, .. } => match backlog_board {
            Some(board) => board_snapshot(client, cache, board, refresh).map(Some),
            None => Ok(None),
        },
    }
}

/// What the Sprint board shows.
#[derive(Clone, Debug)]
pub struct SprintView {
    pub source: SprintSource,
    /// Every sprint, oldest first, for the sprint picker.
    pub sprints: Vec<Sprint>,
    pub board: SprintBoard,
}

/// Everything the Sprint board needs in one call: the source (binding or
/// detected), the sprints, and the chosen sprint's board (`sprint` by id,
/// else [`active_sprint`]). `Ok(None)` when no sprints were found.
pub fn load(
    client: &Monday,
    cache: &Cache,
    binding: &MondayBinding,
    sprint: Option<&str>,
    refresh: bool,
    today: NaiveDate,
) -> Result<Option<SprintView>, TrackerError> {
    let Some(source) = resolve_source(client, cache, binding, today)? else {
        return Ok(None);
    };
    let sprints = list_sprints(client, cache, binding, &source, refresh, today)?;
    let chosen = match sprint {
        Some(id) => sprints.iter().find(|s| s.id == id),
        None => active_sprint(&sprints, today),
    };
    let Some(chosen) = chosen.cloned() else {
        return Ok(None);
    };
    let snapshot = sprint_items(client, cache, &source, &chosen, refresh)?;
    let roles = binding.roles_for(&snapshot.schema);
    let mut board = SprintBoard::build(
        &snapshot.schema,
        &roles,
        &snapshot.items,
        Some(chosen),
        binding.label_for(StatusKey::Done),
        today,
    );
    board.truncated = snapshot.truncated;
    board.fetched_at = snapshot.fetched_at;
    Ok(Some(SprintView {
        source,
        sprints,
        board,
    }))
}

/// The group a card lands in on a sprint's board: one titled like the
/// sprint, else the first that is not archived, else the first.
pub fn landing_group<'a>(schema: &'a BoardSchema, sprint_name: Option<&str>) -> Option<&'a Group> {
    let named = sprint_name.and_then(|name| {
        schema
            .groups
            .iter()
            .find(|g| g.title.trim().eq_ignore_ascii_case(name.trim()))
    });
    named
        .or_else(|| {
            schema.groups.iter().find(|g| {
                !words(&g.title)
                    .iter()
                    .any(|w| w == "archived" || w == "archive")
            })
        })
        .or(schema.groups.first())
}

/// Moves a card into `target` (`None`: the backlog). Dev boards relink the
/// task; one board per sprint moves the item to the target's board.
pub fn move_to_sprint(
    client: &Monday,
    cache: &Cache,
    source: &SprintSource,
    item: &str,
    target: Option<&Sprint>,
) -> Result<(), TrackerError> {
    match source {
        SprintSource::DevBoards {
            tasks_board,
            sprint_column,
            ..
        } => {
            let ids: Vec<String> = target.map(|s| vec![s.id.clone()]).unwrap_or_default();
            client.set_relation(tasks_board, item, sprint_column, &ids)
        }
        SprintSource::BoardPerSprint { backlog_board, .. } => {
            let (board, name) = match target {
                Some(sprint) => (sprint.board_id.as_str(), Some(sprint.name.as_str())),
                None => (
                    backlog_board
                        .as_deref()
                        .ok_or_else(|| TrackerError::Api("Choose a backlog board first.".into()))?,
                    None,
                ),
            };
            let schema = board_schema(client, cache, board)?;
            let group = landing_group(&schema, name)
                .ok_or_else(|| TrackerError::Api("That board has no group to move into.".into()))?;
            client.move_item_to_board(board, &group.id, item)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::integrations::{monday::Transport, Cell, Column, PeopleCell, Provider};
    use serde_json::{json, Value};
    use std::sync::{Arc, Mutex};

    fn day(y: i32, m: u32, d: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, d).unwrap()
    }

    fn board(id: &str, name: &str, workspace: &str) -> Container {
        Container {
            id: id.into(),
            name: name.into(),
            workspace: Some(workspace.into()),
        }
    }

    #[test]
    fn sprint_names_are_read_with_the_closest_year() {
        let today = day(2026, 12, 5);
        let s = parse_sprint_name("Sprint 14 (16/11 - 30/11)", today).unwrap();
        assert_eq!(
            (s.number, s.start, s.end),
            (Some(14), day(2026, 11, 16), day(2026, 11, 30))
        );
        let s = parse_sprint_name("Sprint 15 (01/12 – 15/12)", today).unwrap();
        assert_eq!((s.start, s.end), (day(2026, 12, 1), day(2026, 12, 15)));
        // Across new year.
        let s = parse_sprint_name("Sprint 17 (29/12 - 12/01)", today).unwrap();
        assert_eq!((s.start, s.end), (day(2026, 12, 29), day(2027, 1, 12)));
        // In January, a December sprint is last year's.
        let s = parse_sprint_name("Sprint 15 (01/12 - 15/12)", day(2027, 1, 3)).unwrap();
        assert_eq!(s.start, day(2026, 12, 1));
        // An early-January sprint seen in December is next year's.
        let s = parse_sprint_name("Sprint 18 (13/01 - 26/01)", today).unwrap();
        assert_eq!(s.start, day(2027, 1, 13));
        // Explicit years win.
        let s = parse_sprint_name("Sprint 3 (1.2.2025 - 14.2.2025)", today).unwrap();
        assert_eq!((s.start, s.end), (day(2025, 2, 1), day(2025, 2, 14)));
        let s = parse_sprint_name("sprint #9 (28/02/25-13/03)", today).unwrap();
        assert_eq!((s.number, s.end), (Some(9), day(2025, 3, 13)));
        assert!(parse_sprint_name("Sprint-Ready", today).is_none());
        assert!(parse_sprint_name("Sprints", today).is_none());
        assert!(parse_sprint_name("Release 16/11 - 30/11", today).is_none());
        assert!(parse_sprint_name("Sprint 1 (31/02 - 10/03)", today).is_none());
    }

    #[test]
    fn states_and_the_active_sprint_follow_today() {
        let today = day(2026, 12, 5);
        let boards = [
            board("14", "Sprint 14 (16/11 - 30/11)", "PRODUCT HUB"),
            board("15", "Sprint 15 (01/12 - 15/12)", "PRODUCT HUB"),
            board("16", "Sprint 16 (16/12 - 29/12)", "PRODUCT HUB"),
            board("r", "Sprint-Ready", "PRODUCT HUB"),
            board("x", "Sprint 2 (01/12 - 15/12)", "Other"),
        ];
        let sprints = per_board_sprints(&boards, &[], Some("PRODUCT HUB"), today);
        let states: Vec<_> = sprints.iter().map(|s| (s.id.as_str(), s.state)).collect();
        assert_eq!(
            states,
            [
                ("14", SprintState::Completed),
                ("15", SprintState::Active),
                ("16", SprintState::Planned)
            ]
        );
        assert_eq!(active_sprint(&sprints, today).unwrap().id, "15");
        assert_eq!(sprints[1].days_left(today), Some(11));
        assert_eq!(sprints[1].days_left(day(2026, 12, 15)), Some(1));
        assert_eq!(sprints[0].days_left(today), Some(0));
        // Between sprints: the next planned one.
        let gap = per_board_sprints(&boards[..1], &[], None, today);
        assert_eq!(
            active_sprint(&gap, today).unwrap().id,
            "14",
            "only a completed one"
        );
        let ahead = per_board_sprints(&[boards[0].clone(), boards[2].clone()], &[], None, today);
        assert_eq!(active_sprint(&ahead, today).unwrap().id, "16");
        // An explicit list keeps boards whose names do not parse.
        let listed = per_board_sprints(&boards, &["r".into(), "15".into()], None, today);
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[1].name, "Sprint-Ready");
    }

    fn schema(id: &str, name: &str, columns: &[(&str, &str, &str)]) -> BoardSchema {
        BoardSchema {
            id: id.into(),
            name: name.into(),
            columns: columns
                .iter()
                .map(|(id, title, kind)| Column {
                    id: (*id).into(),
                    title: (*title).into(),
                    kind: (*kind).into(),
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn detection_prefers_the_shape_the_bound_board_belongs_to() {
        let today = day(2026, 12, 5);
        let boards = [
            board("ready", "Sprint-Ready", "PRODUCT HUB"),
            board("s14", "Sprint 14 (16/11 - 30/11)", "PRODUCT HUB"),
            board("epics", "Epics", "Dev"),
            board("sprints", "Sprints", "Dev"),
            board("tasks", "Tasks", "Dev"),
        ];
        let mut tasks = schema(
            "tasks",
            "Tasks",
            &[
                ("task_sprint", "Sprint", "board_relation"),
                ("task_epic", "Epic", "board_relation"),
            ],
        );
        tasks.relations = vec![
            ("task_sprint".into(), vec!["sprints".into()]),
            ("task_epic".into(), vec!["epics".into()]),
        ];
        let dev = SprintSource::DevBoards {
            sprints_board: "sprints".into(),
            tasks_board: "tasks".into(),
            sprint_column: "task_sprint".into(),
        };
        let per_board = SprintSource::BoardPerSprint {
            boards: vec![],
            workspace: Some("PRODUCT HUB".into()),
            backlog_board: Some("ready".into()),
        };
        let schemas = [tasks.clone()];
        assert_eq!(
            detect_source(&boards, &schemas, Some("tasks"), today),
            Some(dev.clone())
        );
        assert_eq!(
            detect_source(&boards, &schemas, Some("ready"), today),
            Some(per_board.clone())
        );
        assert_eq!(
            detect_source(&boards, &schemas, Some("s14"), today),
            Some(per_board.clone())
        );
        assert_eq!(
            detect_source(&boards, &schemas, None, today),
            Some(per_board)
        );
        // Without sprint boards, the dev boards; without relation settings,
        // the workspace's "Sprints" board.
        tasks.relations.clear();
        assert_eq!(
            detect_source(&boards[2..], &[tasks], None, today),
            Some(dev)
        );
        assert_eq!(detect_source(&boards[2..], &[], None, today), None);
    }

    fn status(label: &str) -> StatusOption {
        StatusOption {
            label: label.into(),
            color: Some("#fff".into()),
            done: false,
        }
    }

    fn item(id: &str, status: Option<&str>, cells: Vec<Cell>) -> WorkItem {
        WorkItem {
            provider: Provider::Monday,
            id: id.into(),
            board_id: "s15".into(),
            title: format!("Card {id}"),
            url: String::new(),
            group: None,
            statuses: status
                .map(|label| StatusCell {
                    column: "status".into(),
                    label: label.into(),
                    color: None,
                })
                .into_iter()
                .chain([StatusCell {
                    column: "priority".into(),
                    label: "High".into(),
                    color: Some("#007eb5".into()),
                }])
                .collect(),
            people: vec![PeopleCell {
                column: "assignee".into(),
                people: vec!["7".into()],
                names: vec!["Zoë".into()],
            }],
            updated_at: None,
            cells,
        }
    }

    fn cell(column: &str, kind: &str, text: &str) -> Cell {
        Cell {
            column: column.into(),
            kind: kind.into(),
            text: text.into(),
            ids: vec![],
        }
    }

    fn sprint_schema() -> BoardSchema {
        let mut schema = schema(
            "s15",
            "Sprint 15 (01/12 - 15/12)",
            &[
                ("status", "Status", "status"),
                ("assignee", "Assignee", "people"),
                ("priority", "Priority", "status"),
                ("due_date", "Due date", "date"),
                ("type", "Type", "dropdown"),
                ("sp", "Sprint Points", "numbers"),
                ("subtasks", "Subitems", "subtasks"),
            ],
        );
        schema.statuses = vec![(
            "status".into(),
            vec![
                status("Working on it"),
                status("Done"),
                status("Stuck"),
                status("test completed"),
            ],
        )];
        schema.status_order = vec!["status".into()];
        schema
    }

    #[test]
    fn lanes_without_a_stated_order_follow_a_usual_workflow() {
        let today = day(2026, 12, 5);
        let mut schema = sprint_schema();
        schema.status_order.clear();
        schema.statuses = vec![(
            "status".into(),
            [
                "Working on it",
                "Done",
                "Stuck",
                "Ready for review",
                "Not started",
                "To do",
                "Design",
            ]
            .into_iter()
            .map(status)
            .collect(),
        )];
        let roles = BoardRoles::detect(&schema);
        let board = SprintBoard::build(&schema, &roles, &[], None, None, today);
        let lanes: Vec<&str> = board.lanes.iter().map(|l| l.title()).collect();
        assert_eq!(
            lanes,
            [
                "Not started",
                "To do",
                "Design",
                "Working on it",
                "Ready for review",
                "Stuck",
                "Done",
                "No status"
            ]
        );
    }

    #[test]
    fn a_sprint_board_has_lanes_in_board_order_and_a_summary() {
        let today = day(2026, 12, 5);
        let schema = sprint_schema();
        let roles = BoardRoles::detect(&schema);
        let mut subtasks = cell("subtasks", "subtasks", "");
        subtasks.ids = vec!["91".into(), "92".into()];
        let items = vec![
            item(
                "1",
                Some("Working on it"),
                vec![
                    cell("sp", "numbers", "3"),
                    cell("due_date", "date", "2026-12-01"),
                    subtasks,
                ],
            ),
            item(
                "2",
                Some("Done"),
                vec![
                    cell("sp", "numbers", "5"),
                    cell("type", "dropdown", "Bug, UI"),
                ],
            ),
            item("3", None, vec![]),
            item("4", Some("Legacy"), vec![cell("sp", "numbers", "2")]),
        ];
        let sprints = per_board_sprints(
            &[board("s15", "Sprint 15 (01/12 - 15/12)", "P")],
            &[],
            None,
            today,
        );
        let board = SprintBoard::build(
            &schema,
            &roles,
            &items,
            sprints.first().cloned(),
            None,
            today,
        );
        let lanes: Vec<_> = board
            .lanes
            .iter()
            .map(|l| (l.title(), l.cards.len(), l.done))
            .collect();
        assert_eq!(
            lanes,
            [
                ("Working on it", 1, false),
                ("Done", 1, true),
                ("Stuck", 0, false),
                ("test completed", 0, false),
                ("Legacy", 1, false),
                ("No status", 1, false)
            ]
        );
        let one = board.card("1").unwrap();
        assert_eq!(one.points, Some(3.0));
        assert_eq!(one.subitems, 2);
        assert!(one.overdue(today));
        assert_eq!(one.priority.as_ref().unwrap().label, "High");
        assert_eq!(one.people, ["Zoë"]);
        assert_eq!(board.card("2").unwrap().kind, ["Bug", "UI"]);
        let s = &board.summary;
        assert_eq!(
            (s.cards, s.done, s.points_total, s.points_done),
            (4, 1, 10.0, 5.0)
        );
        assert_eq!(s.days_left, Some(11));
        assert!((s.progress - 0.5).abs() < 1e-6);
        // The binding's Done label decides when set.
        let board = SprintBoard::build(&schema, &roles, &items, None, Some("Legacy"), today);
        assert_eq!(board.summary.done, 1);
        assert!(board.card("4").unwrap().done);
        assert!(!board.card("2").unwrap().done);
    }

    #[test]
    fn done_labels_by_flag_binding_or_name() {
        let mut flagged = status("Shipped");
        flagged.done = true;
        assert!(is_done("Shipped", &[flagged.clone(), status("Done")], None));
        assert!(!is_done("Done", &[flagged, status("Done")], None));
        assert!(is_done("Done", &[status("Done")], None));
        assert!(is_done("completed", &[], None));
        assert!(!is_done("test completed", &[], None));
        assert!(is_done("Merged", &[], Some("merged")));
    }

    #[test]
    fn dev_sprints_read_timeline_flags_and_goal() {
        let today = day(2026, 12, 5);
        let schema = schema(
            "sprints",
            "Sprints",
            &[
                ("timeline", "Sprint timeline", "timeline"),
                ("active", "Sprint activation", "checkbox"),
                ("completed", "Sprint completed", "checkbox"),
                ("goals", "Sprint goals", "long_text"),
            ],
        );
        let roles = BoardRoles::detect(&schema);
        let sprint = |id: &str, name: &str, cells: Vec<Cell>| WorkItem {
            title: name.into(),
            statuses: vec![],
            people: vec![],
            ..item(id, None, cells)
        };
        let snapshot = BoardSnapshot {
            schema,
            items: vec![
                sprint(
                    "a",
                    "Sprint 1",
                    vec![
                        cell("timeline", "timeline", "2026-11-16 - 2026-11-29"),
                        cell("completed", "checkbox", "true"),
                    ],
                ),
                sprint(
                    "b",
                    "Sprint 2",
                    vec![
                        cell("timeline", "timeline", "2026-11-30 - 2026-12-13"),
                        cell("goals", "long_text", "Ship login"),
                    ],
                ),
                // Marked active though its dates are ahead.
                sprint(
                    "c",
                    "Sprint 3",
                    vec![
                        cell("timeline", "timeline", "2026-12-14 - 2026-12-27"),
                        cell("active", "checkbox", "true"),
                    ],
                ),
            ],
            ..Default::default()
        };
        let sprints = dev_sprints(&snapshot, &roles, today);
        let states: Vec<_> = sprints.iter().map(|s| s.state).collect();
        assert_eq!(
            states,
            [
                SprintState::Completed,
                SprintState::Active,
                SprintState::Active
            ]
        );
        assert_eq!(sprints[1].goal.as_deref(), Some("Ship login"));
        assert_eq!(sprints[1].number, Some(2));
        assert_eq!(
            active_sprint(&sprints, today).unwrap().id,
            "c",
            "the latest started active one"
        );
    }

    #[test]
    fn landing_groups_skip_archived_ones() {
        let mut schema = sprint_schema();
        let group = |id: &str, title: &str| Group {
            id: id.into(),
            title: title.into(),
            color: None,
        };
        schema.groups = vec![
            group("arch", "Archived (ClickUp)"),
            group("g15", "Sprint 15 (01/12 - 15/12)"),
            group("new", "New Group"),
        ];
        assert_eq!(
            landing_group(&schema, Some("Sprint 15 (01/12 - 15/12)"))
                .unwrap()
                .id,
            "g15"
        );
        assert_eq!(landing_group(&schema, None).unwrap().id, "g15");
        assert_eq!(landing_group(&schema, Some("other")).unwrap().id, "g15");
    }

    /// Answers requests in turn and keeps what was sent.
    #[derive(Clone, Default)]
    struct Script {
        answers: Arc<Mutex<Vec<Value>>>,
        sent: Arc<Mutex<Vec<Value>>>,
    }

    impl Transport for Script {
        fn post(&self, _: &str, body: &Value) -> Result<(u16, Value), String> {
            self.sent.lock().unwrap().push(body.clone());
            let mut answers = self.answers.lock().unwrap();
            Ok(if answers.is_empty() {
                (500, Value::Null)
            } else {
                (200, answers.remove(0))
            })
        }
    }

    #[test]
    fn load_opens_the_active_sprint_board_from_the_cache_and_one_request() {
        let today = day(2026, 12, 5);
        let dir = tempfile::tempdir().unwrap();
        let cache = Cache::new(dir.path(), Provider::Monday);
        cache
            .save_boards(&[
                board("s14", "Sprint 14 (16/11 - 30/11)", "P"),
                board("s15", "Sprint 15 (01/12 - 15/12)", "P"),
                board("ready", "Sprint-Ready", "P"),
            ])
            .unwrap();
        let first = json!({ "data": { "boards": [ {
            "id": "s15", "name": "Sprint 15 (01/12 - 15/12)",
            "columns": [
                { "id": "status", "title": "Status", "type": "status", "settings": { "labels": [
                    { "label": "Working on it", "index": 0 }, { "label": "Done", "index": 1 } ] } },
                { "id": "sp", "title": "Sprint Points", "type": "numbers", "settings": {} }
            ],
            "groups": [ { "id": "g", "title": "Sprint 15 (01/12 - 15/12)" } ],
            "items_page": { "cursor": null, "items": [ {
                "id": "1", "name": "Login", "board": { "id": "s15" },
                "column_values": [
                    { "id": "status", "type": "status", "text": "Done", "label": "Done" },
                    { "id": "sp", "type": "numbers", "text": "8" } ] } ] }
        } ] } });
        let script = Script {
            answers: Arc::new(Mutex::new(vec![first])),
            ..Default::default()
        };
        let client = Monday::with_transport("tok".into(), Box::new(script.clone()));
        let binding = MondayBinding {
            board: "ready".into(),
            sprint_source: Some(SprintSource::BoardPerSprint {
                boards: vec![],
                workspace: Some("P".into()),
                backlog_board: Some("ready".into()),
            }),
            ..Default::default()
        };
        let view = load(&client, &cache, &binding, None, false, today)
            .unwrap()
            .unwrap();
        assert_eq!(view.sprints.len(), 2);
        assert_eq!(view.board.sprint.as_ref().unwrap().id, "s15");
        assert_eq!(view.board.summary.points_done, 8.0);
        assert_eq!(view.board.lanes[1].cards[0].title, "Login");
        assert_eq!(
            script.sent.lock().unwrap().len(),
            2,
            "the board and its views; the board list came from the cache"
        );
        // The second open is all cache.
        let again = load(&client, &cache, &binding, Some("s15"), false, today)
            .unwrap()
            .unwrap();
        assert_eq!(again.board.summary.cards, 1);
        assert_eq!(script.sent.lock().unwrap().len(), 2);
        // Moving the card back to the backlog goes to the backlog's first group.
        cache
            .save_board(&BoardSnapshot {
                schema: BoardSchema {
                    id: "ready".into(),
                    groups: vec![Group {
                        id: "topics".into(),
                        title: "Ready".into(),
                        color: None,
                    }],
                    ..Default::default()
                },
                fetched_at: crate::time::now_ms(),
                ..Default::default()
            })
            .unwrap();
        script
            .answers
            .lock()
            .unwrap()
            .push(json!({ "data": { "move_item_to_board": { "id": "1" } } }));
        move_to_sprint(&client, &cache, &view.source, "1", None).unwrap();
        let sent = script.sent.lock().unwrap();
        assert_eq!(
            sent[2]["variables"],
            json!({ "board": "ready", "group": "topics", "item": "1" })
        );
    }
}
