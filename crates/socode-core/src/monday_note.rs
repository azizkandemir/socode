//! Old monday.com notes: a note that showed one monday board. Boards now
//! live in Sprint mode (docs/native/sprint-board.md); such notes are kept,
//! and opening one opens Sprint mode on its board. The body holds which
//! board, as JSON.
use serde::Deserialize;

/// The note type a monday note carries in the note languages table.
pub const MONDAY: &str = "monday";

/// What a monday note's body holds. Other keys old notes carry are ignored.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MondayNote {
    /// The board id; empty when none was chosen.
    #[serde(default)]
    pub board: String,
    #[serde(default)]
    pub board_name: String,
    /// Only the items assigned to the signed-in user.
    #[serde(default)]
    pub mine: bool,
}

impl MondayNote {
    /// The settings a note's body holds; an empty or unreadable body has no board.
    pub fn parse(body: &str) -> Self {
        serde_json::from_str(body).unwrap_or_default()
    }

    pub fn has_board(&self) -> bool {
        !self.board.trim().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_old_note_body_still_reads_and_the_type_is_no_longer_offered() {
        let note = MondayNote::parse(
            r#"{"board":"9","boardName":"Sprint","groupBy":"group","mine":true}"#,
        );
        assert_eq!(
            note,
            MondayNote {
                board: "9".into(),
                board_name: "Sprint".into(),
                mine: true,
            }
        );
        assert!(note.has_board());
        assert!(!MondayNote::parse("").has_board());
        assert!(!MondayNote::parse("not json").has_board());
        // Old notes keep their type; new ones cannot take it.
        assert_eq!(crate::notes::note_type(MONDAY), MONDAY);
        assert!(crate::notes::matching_board_types("mond").is_empty());
    }
}
