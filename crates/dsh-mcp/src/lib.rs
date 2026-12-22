//! Model Context Protocol client: stdio, streamable HTTP and legacy SSE.
//!
//! Public entry point is [`McpClient`]. Transport configuration lives in [`McpTransportConfig`]
//! and [`McpServerConfig`]; payload types are re-exported from [`types`].
//!
//! Known limits: no OAuth, no Streamable HTTP GET notification stream, no client-side roots/sampling/
//! elicitation capabilities, no automatic reconnect, and legacy SSE endpoints must be same-origin
//! with the configured URL. Request ids are numeric; server responses with non-numeric ids are ignored.

mod client;
mod config;
mod jsonrpc;
mod transport;
mod types;

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub use client::{McpClient, DEFAULT_TIMEOUT, PROTOCOL_VERSION};
pub use config::load_server_configs;
pub use jsonrpc::{RpcError, RpcMessage, SseEvent, SseParser};
pub use types::{
    McpCallResult, McpContent, McpPrompt, McpPromptArgument, McpPromptMessage, McpPromptResult,
    McpResource, McpResourceContents, McpTool,
};

/// Largest accepted JSON-RPC message, SSE event or stdio line, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;

fn default_true() -> bool {
    true
}

/// Transport settings for one MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum McpTransportConfig {
    /// Spawn a child process and speak newline-delimited JSON-RPC over stdin/stdout.
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        /// Extra environment variables; the parent environment is inherited.
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
    },
    /// Streamable HTTP: POST JSON-RPC to the configured URL; responses may be JSON or SSE.
    Http {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
    /// Legacy HTTP+SSE: GET the event stream, then POST messages to the announced endpoint.
    Sse {
        url: String,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

/// One configured MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub transport: McpTransportConfig,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl McpServerConfig {
    pub fn new(name: impl Into<String>, transport: McpTransportConfig) -> Self {
        Self {
            name: name.into(),
            transport,
            enabled: true,
        }
    }
}

impl From<McpTransportConfig> for McpServerConfig {
    fn from(transport: McpTransportConfig) -> Self {
        Self::new("mcp", transport)
    }
}

impl From<&McpServerConfig> for McpServerConfig {
    fn from(config: &McpServerConfig) -> Self {
        config.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn transport_config_serde_roundtrip() {
        let config = McpServerConfig::new(
            "demo",
            McpTransportConfig::Stdio {
                command: "mock-server".into(),
                args: vec!["--flag".into()],
                env: BTreeMap::from([("KEY".to_string(), "value".to_string())]),
                cwd: None,
            },
        );
        let value = serde_json::to_value(&config).unwrap();
        assert_eq!(value["transport"]["type"], "stdio");
        assert_eq!(value["enabled"], true);
        let decoded: McpServerConfig = serde_json::from_value(value).unwrap();
        assert_eq!(decoded, config);
    }

    #[test]
    fn server_config_defaults_enabled_and_accepts_transport_conversion() {
        let http: McpServerConfig = serde_json::from_value(json!({
            "name": "remote",
            "transport": {"type": "http", "url": "http://127.0.0.1:1234/mcp"}
        }))
        .unwrap();
        assert!(http.enabled);
        assert!(matches!(http.transport, McpTransportConfig::Http { .. }));
        let from_transport = McpServerConfig::from(McpTransportConfig::Sse {
            url: "http://127.0.0.1:1/sse".into(),
            headers: BTreeMap::new(),
        });
        assert_eq!(from_transport.name, "mcp");
        assert!(from_transport.enabled);
    }
}
