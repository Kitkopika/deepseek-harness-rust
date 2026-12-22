//! MCP client: initialize handshake plus tools, resources and prompts.

use std::time::Duration;

use dsh_core::{DshError, Result, ToolDefinition};
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::transport::Transport;
use crate::types::{
    McpCallResult, McpPrompt, McpPromptResult, McpResource, McpResourceContents, McpTool,
};
use crate::McpServerConfig;

/// Default per-request timeout used by [`McpClient::connect`].
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(60);

/// Protocol revision requested during initialize.
pub const PROTOCOL_VERSION: &str = "2025-03-26";

const CLIENT_NAME: &str = "dsh-mcp";
const MAX_PAGES: usize = 100;

#[derive(Debug, Deserialize)]
struct ListToolsResult {
    #[serde(default)]
    tools: Vec<McpTool>,
    #[serde(default, rename = "nextCursor")]
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ListResourcesResult {
    #[serde(default)]
    resources: Vec<McpResource>,
    #[serde(default, rename = "nextCursor")]
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ListPromptsResult {
    #[serde(default)]
    prompts: Vec<McpPrompt>,
    #[serde(default, rename = "nextCursor")]
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ReadResourceResult {
    #[serde(default)]
    contents: Vec<McpResourceContents>,
}

fn decode<T: DeserializeOwned>(value: Value, method: &str) -> Result<T> {
    serde_json::from_value(value)
        .map_err(|e| DshError::Protocol(format!("invalid {method} result: {e}")))
}

/// Connected MCP server. Call [`McpClient::shutdown`] when done; dropping a stdio client kills its child.
pub struct McpClient {
    config: McpServerConfig,
    transport: Transport,
    timeout: Duration,
    protocol_version: String,
    server_info: Option<Value>,
    server_capabilities: Option<Value>,
    instructions: Option<String>,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpClient")
            .field("config", &self.config)
            .field("timeout", &self.timeout)
            .field("protocol_version", &self.protocol_version)
            .field("server_info", &self.server_info)
            .finish()
    }
}

impl McpClient {
    /// Connect using the default request timeout and perform the initialize handshake.
    pub async fn connect(config: impl Into<McpServerConfig>) -> Result<Self> {
        Self::connect_with_timeout(config, DEFAULT_TIMEOUT).await
    }

    /// Connect with an explicit per-request timeout (also bounds the startup handshake).
    pub async fn connect_with_timeout(
        config: impl Into<McpServerConfig>,
        timeout: Duration,
    ) -> Result<Self> {
        let config = config.into();
        if !config.enabled {
            return Err(DshError::Config(format!(
                "MCP server '{}' is disabled",
                config.name
            )));
        }
        let transport = Transport::start(&config.name, &config.transport, timeout).await?;
        let mut client = Self {
            config,
            transport,
            timeout,
            protocol_version: PROTOCOL_VERSION.to_string(),
            server_info: None,
            server_capabilities: None,
            instructions: None,
        };
        if let Err(error) = client.initialize().await {
            let _ = client.transport.shutdown().await;
            return Err(error);
        }
        Ok(client)
    }

    async fn initialize(&mut self) -> Result<()> {
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": { "name": CLIENT_NAME, "version": env!("CARGO_PKG_VERSION") },
        });
        let result = self
            .transport
            .request("initialize", Some(params), self.timeout)
            .await?;
        let object = result
            .as_object()
            .ok_or_else(|| DshError::Protocol("initialize result must be an object".to_string()))?;
        let version = object
            .get("protocolVersion")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                DshError::Protocol("initialize result is missing protocolVersion".to_string())
            })?;
        self.protocol_version = version.to_string();
        self.transport.set_protocol_version(&self.protocol_version);
        self.server_info = object.get("serverInfo").cloned();
        self.server_capabilities = object.get("capabilities").cloned();
        self.instructions = object
            .get("instructions")
            .and_then(Value::as_str)
            .map(str::to_string);
        self.transport
            .notify("notifications/initialized", None, self.timeout)
            .await?;
        Ok(())
    }

    async fn request(&self, method: &str, params: Option<Value>) -> Result<Value> {
        self.transport.request(method, params, self.timeout).await
    }

    async fn list_paged<T>(
        &self,
        method: &str,
        mut parse: impl FnMut(Value) -> Result<(Vec<T>, Option<String>)>,
    ) -> Result<Vec<T>> {
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let params = match &cursor {
                Some(cursor) => json!({ "cursor": cursor }),
                None => json!({}),
            };
            let (page, next) = parse(self.request(method, Some(params)).await?)?;
            items.extend(page);
            match next.filter(|cursor| !cursor.is_empty()) {
                Some(next) => cursor = Some(next),
                None => return Ok(items),
            }
        }
        Err(DshError::Protocol(format!(
            "{method} pagination exceeded {MAX_PAGES} pages"
        )))
    }

    /// List every tool, following `nextCursor` pagination.
    pub async fn list_tools(&self) -> Result<Vec<McpTool>> {
        self.list_paged("tools/list", |value| {
            let page: ListToolsResult = decode(value, "tools/list")?;
            Ok((page.tools, page.next_cursor))
        })
        .await
    }

    /// List every tool already converted to harness tool definitions.
    pub async fn list_tool_definitions(&self) -> Result<Vec<ToolDefinition>> {
        Ok(self
            .list_tools()
            .await?
            .iter()
            .map(McpTool::to_tool_definition)
            .collect())
    }

    /// Call a tool. MCP tool-level failures return `Ok` with `is_error == true`.
    pub async fn call_tool(&self, name: &str, arguments: Value) -> Result<McpCallResult> {
        let arguments = match arguments {
            Value::Null => json!({}),
            Value::Object(map) => Value::Object(map),
            _ => {
                return Err(DshError::Mcp(format!(
                    "tools/call arguments for '{name}' must be a JSON object"
                )))
            }
        };
        let result = self
            .request(
                "tools/call",
                Some(json!({ "name": name, "arguments": arguments })),
            )
            .await?;
        decode(result, "tools/call")
    }

    /// List every resource, following `nextCursor` pagination.
    pub async fn list_resources(&self) -> Result<Vec<McpResource>> {
        self.list_paged("resources/list", |value| {
            let page: ListResourcesResult = decode(value, "resources/list")?;
            Ok((page.resources, page.next_cursor))
        })
        .await
    }

    /// Read a resource by URI; returns every content entry the server sent.
    pub async fn read_resource(&self, uri: &str) -> Result<Vec<McpResourceContents>> {
        let result = self
            .request("resources/read", Some(json!({ "uri": uri })))
            .await?;
        let page: ReadResourceResult = decode(result, "resources/read")?;
        Ok(page.contents)
    }

    /// List every prompt, following `nextCursor` pagination.
    pub async fn list_prompts(&self) -> Result<Vec<McpPrompt>> {
        self.list_paged("prompts/list", |value| {
            let page: ListPromptsResult = decode(value, "prompts/list")?;
            Ok((page.prompts, page.next_cursor))
        })
        .await
    }

    /// Fetch a prompt by name with optional string arguments.
    pub async fn get_prompt(
        &self,
        name: &str,
        arguments: Option<&Map<String, Value>>,
    ) -> Result<McpPromptResult> {
        let mut params = Map::new();
        params.insert("name".to_string(), Value::String(name.to_string()));
        if let Some(arguments) = arguments {
            params.insert("arguments".to_string(), Value::Object(arguments.clone()));
        }
        let result = self
            .request("prompts/get", Some(Value::Object(params)))
            .await?;
        decode(result, "prompts/get")
    }

    /// Stop the transport. Idempotent; later requests fail with an MCP error.
    pub async fn shutdown(&self) -> Result<()> {
        self.transport.shutdown().await
    }

    pub fn server_name(&self) -> &str {
        &self.config.name
    }

    pub fn protocol_version(&self) -> &str {
        &self.protocol_version
    }

    pub fn server_info(&self) -> Option<&Value> {
        self.server_info.as_ref()
    }

    pub fn server_capabilities(&self) -> Option<&Value> {
        self.server_capabilities.as_ref()
    }

    pub fn instructions(&self) -> Option<&str> {
        self.instructions.as_deref()
    }

    pub fn timeout(&self) -> Duration {
        self.timeout
    }
}
