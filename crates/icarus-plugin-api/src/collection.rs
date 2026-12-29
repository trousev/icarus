//! Tool collections: the uniform surface for plugin tools, MCP servers and the system tools.

use serde_json::{Value, json};

use crate::prompt::ToolInfo;

/// How much of a collection the system prompt shows. The rest is available on demand through
/// `get_tools` (described) and `get_tool_schema` (full for one tool).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolVisibility {
    /// Collection name and description only.
    Brief,
    /// Name and description, plus the tool names without descriptions or schemas.
    #[default]
    Normal,
    /// Name and description, plus tool names and descriptions without schemas.
    Described,
    /// Name and description, plus every tool's name, description and schema.
    Full,
}

/// A named group of tools with one description and one visibility level.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCollection {
    pub name: String,
    pub description: String,
    pub visibility: ToolVisibility,
    pub tools: Vec<ToolInfo>,
    /// The plugin id, or `"engine"` for the system collection.
    pub source: &'static str,
    /// The tool list is only a preview and `describe_collection` must probe for the real one
    /// even when `tools` is not empty (an OAuth MCP server with its sign-out tool).
    #[serde(default)]
    pub needs_probe: bool,
}

impl ToolCollection {
    pub fn new(
        name: impl Into<String>,
        description: impl Into<String>,
        visibility: ToolVisibility,
        tools: Vec<ToolInfo>,
        source: &'static str,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            visibility,
            tools,
            source,
            needs_probe: false,
        }
    }

    /// The collection as the model reads it in the Tools section.
    pub fn render(&self) -> String {
        let mut text = format!("### {}\n", self.name);
        let description = self.description.trim();
        if !description.is_empty() {
            text.push_str(description);
            text.push('\n');
        }
        if self.visibility == ToolVisibility::Brief || self.tools.is_empty() {
            return trim_trailing_newline(text);
        }
        text.push_str("Tools:\n");
        for tool in &self.tools {
            let description = tool.description.trim();
            if self.visibility == ToolVisibility::Normal || description.is_empty() {
                text.push_str(&format!("- `{}`\n", tool.name));
            } else {
                text.push_str(&format!("- `{}` — {}\n", tool.name, description));
            }
            if self.visibility == ToolVisibility::Full {
                let schema = if tool.schema.is_null() {
                    "(not available)".to_owned()
                } else {
                    serde_json::to_string(&tool.schema).unwrap_or_else(|_| "{}".to_owned())
                };
                text.push_str(&format!("  Schema: {schema}\n"));
            }
        }
        trim_trailing_newline(text)
    }

    /// The `described` view returned by `get_tools`: names and descriptions, never schemas.
    pub fn described(&self) -> String {
        let mut text = format!("Collection: {}\n", self.name);
        let description = self.description.trim();
        if !description.is_empty() {
            text.push_str(description);
            text.push('\n');
        }
        if self.tools.is_empty() {
            text.push_str("No tools are listed for this collection.");
            return text;
        }
        text.push_str("Tools:\n");
        for tool in &self.tools {
            let description = tool.description.trim();
            if description.is_empty() {
                text.push_str(&format!("- `{}`\n", tool.name));
            } else {
                text.push_str(&format!("- `{}` — {}\n", tool.name, description));
            }
        }
        trim_trailing_newline(text)
    }
}

fn trim_trailing_newline(mut text: String) -> String {
    while text.ends_with('\n') {
        text.pop();
    }
    text
}

pub const GET_TOOLS: &str = "get_tools";
pub const GET_TOOL_SCHEMA: &str = "get_tool_schema";

pub const SYSTEM_TOOLS_DESCRIPTION: &str = "Tools are grouped into collections, and each collection below is shown at its own level of detail. Use `get_tools` with a collection name to see all of its tools with their descriptions, and `get_tool_schema` with a tool name to see the JSON Schema of its arguments. Call a tool only when it helps with the request; never invent a tool, collection or argument. Collections are managed by the person in the panel, not changed through tools.";

/// The two system tools every tool surface offers. They are read-only.
pub fn system_tools() -> Vec<ToolInfo> {
    vec![
        ToolInfo {
            name: GET_TOOLS.to_owned(),
            description: "Show the description and the tool list (names and descriptions, without schemas) of one tool collection. Use it when a collection is shown briefly or normally.".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "collection_name": {
                        "type": "string",
                        "description": "The collection name exactly as the Tools section shows it."
                    }
                },
                "required": ["collection_name"]
            }),
            plugin: "engine",
        },
        ToolInfo {
            name: GET_TOOL_SCHEMA.to_owned(),
            description: "Show the JSON Schema of one tool's arguments. Use it when the schema is not shown in the Tools section; never guess arguments.".to_owned(),
            schema: json!({
                "type": "object",
                "properties": {
                    "tool_name": {
                        "type": "string",
                        "description": "The tool name exactly as the Tools section or get_tools shows it."
                    }
                },
                "required": ["tool_name"]
            }),
            plugin: "engine",
        },
    ]
}

/// The built-in `Tools` collection: the system guidance plus the two discovery tools, shown in
/// full. It replaces the separate MCP discovery/call pair.
pub fn system_collection() -> ToolCollection {
    ToolCollection {
        name: "Tools".to_owned(),
        description: SYSTEM_TOOLS_DESCRIPTION.to_owned(),
        visibility: ToolVisibility::Full,
        tools: system_tools(),
        source: "engine",
        needs_probe: false,
    }
}

/// A schema for a tool whose server did not announce one: an empty object.
pub fn empty_schema() -> Value {
    json!({"type": "object", "properties": {}})
}
