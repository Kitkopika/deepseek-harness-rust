//! MCP protocol payload types and conversion to harness tool definitions.

use dsh_core::ToolDefinition;
use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};

fn empty_object_schema() -> Value {
    json!({ "type": "object", "properties": {} })
}

/// Tool advertised by an MCP server (`tools/list`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpTool {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default = "empty_object_schema", rename = "inputSchema")]
    pub input_schema: Value,
    #[serde(
        default,
        rename = "outputSchema",
        skip_serializing_if = "Option::is_none"
    )]
    pub output_schema: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Value>,
}

impl McpTool {
    /// Convert to the harness tool definition; non-object input schemas fall back to an empty object schema.
    pub fn to_tool_definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.clone(),
            description: self.description.clone().unwrap_or_default(),
            parameters: if self.input_schema.is_object() {
                self.input_schema.clone()
            } else {
                empty_object_schema()
            },
        }
    }
}

/// Content block returned by a tool call or prompt. Unknown block types are preserved losslessly.
#[derive(Debug, Clone, PartialEq)]
pub enum McpContent {
    Text {
        text: String,
    },
    Image {
        data: String,
        mime_type: String,
    },
    Audio {
        data: String,
        mime_type: String,
    },
    Resource {
        resource: Value,
    },
    ResourceLink {
        uri: String,
        name: String,
        description: Option<String>,
        mime_type: Option<String>,
    },
    Other(Value),
}

impl McpContent {
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text),
            _ => None,
        }
    }

    fn from_value(value: Value) -> Self {
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        match kind.as_str() {
            "text" => match value.get("text").and_then(Value::as_str) {
                Some(text) => Self::Text {
                    text: text.to_owned(),
                },
                None => Self::Other(value),
            },
            "image" | "audio" => {
                let data = value.get("data").and_then(Value::as_str).map(str::to_owned);
                let mime_type = value
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                match (data, mime_type) {
                    (Some(data), Some(mime_type)) if kind == "image" => {
                        Self::Image { data, mime_type }
                    }
                    (Some(data), Some(mime_type)) => Self::Audio { data, mime_type },
                    _ => Self::Other(value),
                }
            }
            "resource" => match value.get("resource").cloned() {
                Some(resource) => Self::Resource { resource },
                None => Self::Other(value),
            },
            "resource_link" => {
                let uri = value.get("uri").and_then(Value::as_str).map(str::to_owned);
                let name = value.get("name").and_then(Value::as_str).map(str::to_owned);
                match (uri, name) {
                    (Some(uri), Some(name)) => Self::ResourceLink {
                        uri,
                        name,
                        description: value
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        mime_type: value
                            .get("mimeType")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    },
                    _ => Self::Other(value),
                }
            }
            _ => Self::Other(value),
        }
    }
}

impl Serialize for McpContent {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let value = match self {
            Self::Text { text } => json!({ "type": "text", "text": text }),
            Self::Image { data, mime_type } => {
                json!({ "type": "image", "data": data, "mimeType": mime_type })
            }
            Self::Audio { data, mime_type } => {
                json!({ "type": "audio", "data": data, "mimeType": mime_type })
            }
            Self::Resource { resource } => json!({ "type": "resource", "resource": resource }),
            Self::ResourceLink {
                uri,
                name,
                description,
                mime_type,
            } => {
                let mut value = json!({ "type": "resource_link", "uri": uri, "name": name });
                if let Some(description) = description {
                    value["description"] = json!(description);
                }
                if let Some(mime_type) = mime_type {
                    value["mimeType"] = json!(mime_type);
                }
                value
            }
            Self::Other(value) => value.clone(),
        };
        value.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for McpContent {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        if !value.is_object() {
            return Err(D::Error::custom("MCP content block must be an object"));
        }
        Ok(Self::from_value(value))
    }
}

/// Result of `tools/call`. Tool-level failures set `is_error`; JSON-RPC failures are returned as `Err`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct McpCallResult {
    #[serde(default)]
    pub content: Vec<McpContent>,
    #[serde(
        default,
        rename = "structuredContent",
        skip_serializing_if = "Option::is_none"
    )]
    pub structured_content: Option<Value>,
    #[serde(default, rename = "isError")]
    pub is_error: bool,
}

impl McpCallResult {
    /// Join all text content blocks with newlines.
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(McpContent::text)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// Resource advertised by an MCP server (`resources/list`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpResource {
    pub uri: String,
    #[serde(default)]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
}

/// One entry returned by `resources/read`; either `text` or `blob` (base64) is set.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpResourceContents {
    pub uri: String,
    #[serde(default, rename = "mimeType", skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob: Option<String>,
}

/// Argument accepted by a prompt (`prompts/list`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpPromptArgument {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub required: bool,
}

/// Prompt advertised by an MCP server (`prompts/list`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpPrompt {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub arguments: Vec<McpPromptArgument>,
}

/// One message returned by `prompts/get`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpPromptMessage {
    pub role: String,
    pub content: McpContent,
}

/// Result of `prompts/get`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct McpPromptResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub messages: Vec<McpPromptMessage>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_conversion_uses_description_and_schema() {
        let tool: McpTool = serde_json::from_value(json!({
            "name": "echo",
            "description": "Echo text.",
            "inputSchema": {"type": "object", "properties": {"text": {"type": "string"}}, "required": ["text"]}
        }))
        .unwrap();
        let definition = tool.to_tool_definition();
        assert_eq!(definition.name, "echo");
        assert_eq!(definition.description, "Echo text.");
        assert_eq!(definition.parameters["required"], json!(["text"]));
    }

    #[test]
    fn tool_conversion_defaults_missing_description_and_schema() {
        let tool: McpTool = serde_json::from_value(json!({"name": "noop"})).unwrap();
        assert_eq!(tool.description, None);
        assert_eq!(tool.input_schema, empty_object_schema());
        let definition = tool.to_tool_definition();
        assert_eq!(definition.description, "");
        assert_eq!(definition.parameters, empty_object_schema());
        let odd = McpTool {
            input_schema: json!("not-a-schema"),
            ..tool
        };
        assert_eq!(odd.to_tool_definition().parameters, empty_object_schema());
    }

    #[test]
    fn call_result_parses_typed_and_unknown_content() {
        let result: McpCallResult = serde_json::from_value(json!({
            "content": [
                {"type": "text", "text": "hello"},
                {"type": "image", "data": "aGk=", "mimeType": "image/png"},
                {"type": "resource_link", "uri": "mock://x", "name": "x", "description": "d"},
                {"type": "future-block", "payload": 42}
            ],
            "structuredContent": {"ok": true},
            "isError": false
        }))
        .unwrap();
        assert_eq!(result.text(), "hello");
        assert_eq!(
            result.content[1],
            McpContent::Image {
                data: "aGk=".into(),
                mime_type: "image/png".into()
            }
        );
        assert!(
            matches!(&result.content[2], McpContent::ResourceLink { uri, .. } if uri == "mock://x")
        );
        assert_eq!(
            result.content[3],
            McpContent::Other(json!({"type": "future-block", "payload": 42}))
        );
        assert_eq!(result.structured_content, Some(json!({"ok": true})));
        assert!(!result.is_error);
        let roundtrip: McpCallResult =
            serde_json::from_value(serde_json::to_value(&result).unwrap()).unwrap();
        assert_eq!(roundtrip, result);
    }

    #[test]
    fn tool_error_result_keeps_text_and_flag() {
        let result: McpCallResult = serde_json::from_value(json!({
            "content": [{"type": "text", "text": "boom"}],
            "isError": true
        }))
        .unwrap();
        assert!(result.is_error);
        assert_eq!(result.text(), "boom");
    }

    #[test]
    fn resource_and_prompt_types_roundtrip() {
        let resource: McpResource = serde_json::from_value(
            json!({"uri": "mock://a", "name": "a", "mimeType": "text/plain"}),
        )
        .unwrap();
        assert_eq!(resource.mime_type.as_deref(), Some("text/plain"));
        let contents: McpResourceContents =
            serde_json::from_value(json!({"uri": "mock://a", "text": "hi"})).unwrap();
        assert_eq!(contents.text.as_deref(), Some("hi"));
        let prompt: McpPromptResult = serde_json::from_value(json!({
            "description": "greet",
            "messages": [{"role": "user", "content": {"type": "text", "text": "hello"}}]
        }))
        .unwrap();
        assert_eq!(prompt.messages[0].content.text(), Some("hello"));
    }
}
