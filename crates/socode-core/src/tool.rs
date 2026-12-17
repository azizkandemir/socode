//! Provider-neutral tool presentation, persisted as a native `tool` row.
use serde::{Deserialize, Serialize};
mod presentation;
pub mod tasks;
pub use presentation::{
    app_activity, app_cli_action, app_tool, visual_tool, CommandStep, ToolPresentation, VisualStep,
};

/// The app's own step while a conversation carries over from another model.
pub const HANDOFF: &str = "providerHandoff";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: String,
    pub output: String,
    pub state: ToolState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub panel: Option<tasks::Panel>,
    /// Descriptive provider/desktop metadata, separate from actual arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<serde_json::Value>,
    /// Images the tool returned, such as a picture it read or a screenshot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<ToolImage>,
}

/// An image in a tool's result. The provider hands it over as base64; the
/// runtime writes it beside the conversation and keeps only the path, so
/// a later change to the original file never alters what the chat shows.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolImage {
    pub mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<std::path::PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
}

impl ToolImage {
    /// The image blocks of a Claude-style tool result:
    /// `{"type":"image","source":{"type":"base64","media_type":…,"data":…}}`,
    /// or the MCP shape `{"type":"image","mimeType":…,"data":…}`.
    pub fn from_blocks(content: &serde_json::Value) -> Vec<Self> {
        content
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "image")
            .filter_map(|block| {
                let (mime, data) = if block["source"].is_object() {
                    let source = &block["source"];
                    (source["type"] == "base64").then_some(())?;
                    (&source["media_type"], &source["data"])
                } else {
                    (&block["mimeType"], &block["data"])
                };
                let mime = mime.as_str().filter(|m| m.starts_with("image/"))?;
                let data = data.as_str().filter(|d| !d.is_empty())?;
                Some(Self {
                    mime_type: mime.to_owned(),
                    path: None,
                    data: Some(data.to_owned()),
                })
            })
            .collect()
    }

    /// Writes an embedded image into `dir` under a name taken from its
    /// content, so the same picture is stored once, and drops the base64.
    pub fn persist(&mut self, dir: &std::path::Path) -> Result<(), String> {
        use sha2::Digest;
        let Some(data) = &self.data else {
            return Ok(());
        };
        let bytes = crate::composer::decode_image_data(data)?;
        let hash = sha2::Sha256::digest(&bytes);
        let name: String = hash[..8].iter().map(|b| format!("{b:02x}")).collect();
        let extension = match self.mime_type.as_str() {
            "image/jpeg" | "image/jpg" => "jpg",
            "image/gif" => "gif",
            "image/webp" => "webp",
            _ => "png",
        };
        let path = dir.join(format!("tool-{name}.{extension}"));
        if !path.exists() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            let staging = dir.join(format!(".tool-{name}.{extension}.part"));
            std::fs::write(&staging, &bytes).map_err(|e| e.to_string())?;
            std::fs::rename(&staging, &path).map_err(|e| e.to_string())?;
        }
        self.path = Some(path);
        self.data = None;
        Ok(())
    }
}
impl ToolCall {
    pub fn new(id: &str, name: &str) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            input: String::new(),
            output: String::new(),
            state: ToolState::Running,
            panel: None,
            display: None,
            images: Vec::new(),
        }
    }
    pub fn is_compaction(&self) -> bool {
        self.name == "contextCompaction"
    }
    pub fn is_handoff(&self) -> bool {
        self.name == HANDOFF
    }
    /// Session milestones read as a status line rather than a tool step.
    pub fn is_milestone(&self) -> bool {
        self.is_compaction() || self.is_handoff()
    }
    pub fn append_output(&mut self, delta: &str) {
        self.output.push_str(delta);
        self.bound_output();
    }
    pub fn bound_output(&mut self) {
        // Keep a useful tail without retaining unbounded command output in the UI.
        const LIMIT: usize = 64 * 1024;
        if self.output.len() > LIMIT {
            let mut at = self.output.len() - LIMIT;
            while !self.output.is_char_boundary(at) {
                at += 1;
            }
            self.output = format!("… earlier output omitted …\n{}", &self.output[at..]);
        }
    }
    /// One of SOCode's own visual tools, under any provider's naming.
    pub fn visual_step(&self) -> Option<VisualStep> {
        visual_tool(&self.name)
    }
    pub fn summary(&self) -> (String, String) {
        match self.panel() {
            Some(tasks::Panel::Tasks(list)) => return ("Tasks".into(), list.progress()),
            Some(tasks::Panel::Agent(run)) => return ("Agent".into(), run.title().into()),
            None => {}
        }
        let shown = self.presentation();
        (shown.action, shown.target)
    }
}

impl ToolCall {
    /// Provider metadata affects display only. The persisted arguments stay intact.
    pub fn presentation(&self) -> ToolPresentation {
        presentation::present(self, None)
    }
    pub fn presentation_in(&self, cwd: Option<&str>) -> ToolPresentation {
        presentation::present(self, cwd)
    }
    /// Show the provider's actual input rather than the desktop adapter envelope.
    pub fn input_detail(&self) -> String {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&self.input) else {
            return self.input.clone();
        };
        let raw = if value["__desktop"].is_object() {
            value
                .get("rawInput")
                .filter(|raw| !raw.is_null())
                .unwrap_or(&value["__desktop"])
        } else {
            &value
        };
        raw.as_str().map(str::to_owned).unwrap_or_else(|| {
            serde_json::to_string_pretty(raw).unwrap_or_else(|_| self.input.clone())
        })
    }
}

/// Strip a recognized shell launcher for display without executing its script.
pub fn shell_command(command: &str) -> String {
    presentation::shell_command(command)
}

#[cfg(test)]
mod image_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_result_images_are_read_and_stored_once_by_content() {
        let content = json!([
            {"type":"text","text":"Read 1 image"},
            {"type":"image","source":{"type":"base64","media_type":"image/png","data":"iVBORw0KGgo="}},
            {"type":"image","mimeType":"image/jpeg","data":"/9j/4AA="},
            {"type":"image","source":{"type":"url","url":"https://example.com/a.png"}},
            {"type":"image","mimeType":"text/plain","data":"aGk="}
        ]);
        let mut images = ToolImage::from_blocks(&content);
        assert_eq!(
            images
                .iter()
                .map(|i| i.mime_type.as_str())
                .collect::<Vec<_>>(),
            ["image/png", "image/jpeg"]
        );
        let dir = tempfile::tempdir().unwrap();
        let mut again = images[0].clone();
        for image in images.iter_mut().chain([&mut again]) {
            image.persist(dir.path()).unwrap();
            assert!(image.data.is_none());
        }
        assert_eq!(images[0].path, again.path);
        let path = images[0].path.as_ref().unwrap();
        assert!(path
            .file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("tool-"));
        assert_eq!(std::fs::read(path).unwrap(), b"\x89PNG\r\n\x1a\n");
        assert_eq!(images[1].path.as_ref().unwrap().extension().unwrap(), "jpg");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);

        let mut call = ToolCall::new("read", "Read");
        let plain = serde_json::to_string(&call).unwrap();
        assert!(!plain.contains("images"));
        call.images = images;
        let back: ToolCall = serde_json::from_str(&serde_json::to_string(&call).unwrap()).unwrap();
        assert_eq!(back.images, call.images);
    }
}
