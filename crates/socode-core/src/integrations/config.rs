//! A project's tracker settings, kept in the repository at
//! `.socode/integrations.json` (`.monocode/` in projects set up before
//! 2026-12-08, see [`crate::project_files`]) so a team shares one board and one status
//! mapping. Tokens never go here: each person signs in with their own.
use super::{roles::BoardRoles, sprint::SprintSource, StatusKey};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectIntegrations {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub monday: Option<MondayBinding>,
}

/// The monday.com board a project works from.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MondayBinding {
    pub board: String,
    #[serde(default)]
    pub board_name: String,
    /// The status column SOCode reads and writes; the board's first when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_column: Option<String>,
    /// The people column "assigned to me" looks in; any when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub people_column: Option<String>,
    /// SOCode's statuses → this board's labels. Unmapped ones are never written.
    #[serde(default)]
    pub status_map: BTreeMap<StatusKey, String>,
    /// Update items when a PR opens or merges. `None` is "not decided yet":
    /// SOCode asks on the first PR.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_back: Option<bool>,
    /// Where the Sprint board finds sprints; detected when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sprint_source: Option<SprintSource>,
    /// Column role overrides per board id; the key `*` applies to every
    /// board without its own entry (sprint boards copied from one template
    /// share column ids).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub roles: BTreeMap<String, BoardRoles>,
    /// More boards the team works from (the Inbox and the Sprint board's
    /// board pickers list them besides `board`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extra_boards: Vec<String>,
}

impl MondayBinding {
    pub fn label_for(&self, key: StatusKey) -> Option<&str> {
        self.status_map
            .get(&key)
            .map(String::as_str)
            .filter(|l| !l.is_empty())
    }

    /// The role overrides for `board`: its own, else the `*` entry.
    pub fn role_overrides(&self, board: &str) -> Option<&BoardRoles> {
        self.roles.get(board).or_else(|| self.roles.get("*"))
    }

    /// `board`'s column roles: detected from `schema`, the binding's
    /// overrides on top, and the binding's status and people columns when
    /// they are set and no override says otherwise.
    pub fn roles_for(&self, schema: &super::BoardSchema) -> BoardRoles {
        let mut roles = BoardRoles::detect(schema);
        if schema.id == self.board {
            if let Some(column) = &self.status_column {
                roles.status = Some(column.clone());
            }
            if let Some(column) = &self.people_column {
                roles.people = Some(column.clone());
            }
        }
        match self.role_overrides(&schema.id) {
            Some(overrides) => roles.with_overrides(overrides),
            None => roles,
        }
    }

    /// Which of SOCode's statuses a board label stands for.
    pub fn key_for(&self, label: &str) -> Option<StatusKey> {
        self.status_map
            .iter()
            .find(|(_, mapped)| mapped.eq_ignore_ascii_case(label))
            .map(|(key, _)| *key)
    }
}

/// The settings file's name in the project's settings folder.
const FILE: &str = "integrations.json";

impl ProjectIntegrations {
    pub fn path(project: &Path) -> PathBuf {
        crate::project_files::path(project, FILE)
    }

    /// [`Self::path`] as people see it: `.socode/integrations.json`.
    pub fn shown_path(project: Option<&Path>) -> String {
        crate::project_files::shown(project, FILE)
    }

    /// The project's settings; none when the file is missing or unreadable.
    pub fn load(project: &Path) -> Self {
        std::fs::read(Self::path(project))
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, project: &Path) -> Result<(), String> {
        let path = Self::path(project);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        let mut json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        json.push('\n');
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_binding_round_trips_through_the_project_file() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            ProjectIntegrations::load(dir.path()),
            ProjectIntegrations::default()
        );
        let mut binding = MondayBinding {
            board: "123".into(),
            board_name: "Sprint".into(),
            status_column: Some("status".into()),
            ..Default::default()
        };
        binding
            .status_map
            .insert(StatusKey::InReview, "Review".into());
        binding.status_map.insert(StatusKey::Done, "Done".into());
        let config = ProjectIntegrations {
            monday: Some(binding),
        };
        config.save(dir.path()).unwrap();
        let text = std::fs::read_to_string(ProjectIntegrations::path(dir.path())).unwrap();
        assert!(text.contains("\"in-review\": \"Review\""), "{text}");
        assert!(!text.to_lowercase().contains("token"));
        let loaded = ProjectIntegrations::load(dir.path());
        assert_eq!(loaded, config);
        let monday = loaded.monday.unwrap();
        assert_eq!(monday.label_for(StatusKey::Done), Some("Done"));
        assert_eq!(monday.label_for(StatusKey::Todo), None);
        assert_eq!(monday.key_for("review"), Some(StatusKey::InReview));
    }

    #[test]
    fn an_old_file_loads_and_new_fields_round_trip() {
        let old = r#"{"monday":{"board":"9","boardName":"Sprint","statusMap":{"done":"Done"},"writeBack":true}}"#;
        let config: ProjectIntegrations = serde_json::from_str(old).unwrap();
        let mut binding = config.monday.unwrap();
        assert_eq!(binding.board, "9");
        assert!(binding.sprint_source.is_none() && binding.roles.is_empty());
        let text = serde_json::to_string(&binding).unwrap();
        assert!(
            !text.contains("sprintSource") && !text.contains("roles"),
            "{text}"
        );
        binding.sprint_source = Some(SprintSource::BoardPerSprint {
            boards: vec![],
            workspace: Some("PRODUCT HUB".into()),
            backlog_board: Some("5".into()),
        });
        binding.roles.insert(
            "*".into(),
            BoardRoles {
                points: Some("numeric_sp".into()),
                ..Default::default()
            },
        );
        binding.extra_boards.push("7".into());
        let text = serde_json::to_string(&binding).unwrap();
        let back: MondayBinding = serde_json::from_str(&text).unwrap();
        assert_eq!(back, binding);
        assert_eq!(
            back.role_overrides("123").and_then(|r| r.points.as_deref()),
            Some("numeric_sp")
        );
        let schema = super::super::BoardSchema {
            id: "9".into(),
            ..Default::default()
        };
        let mut with_column = back.clone();
        with_column.status_column = Some("stage".into());
        assert_eq!(
            with_column.roles_for(&schema).status.as_deref(),
            Some("stage")
        );
        assert_eq!(
            with_column.roles_for(&schema).points.as_deref(),
            Some("numeric_sp")
        );
    }
}
