//! Load MCP server definitions from the Rust-native `mcp.json` and upstream profile rows.

use std::collections::BTreeMap;
use std::path::Path;

use dsh_core::{DshError, Result};
use serde_json::Value as JsonValue;

use crate::{McpServerConfig, McpTransportConfig};

/// Read enabled server definitions from `$DSH_HOME/mcp.json` and the profile's Cordis YAML rows.
pub fn load_server_configs(home: &Path, profile: &str) -> Result<Vec<McpServerConfig>> {
    let mut by_name: BTreeMap<String, McpServerConfig> = BTreeMap::new();

    let json_path = home.join("mcp.json");
    if json_path.exists() {
        let text = std::fs::read_to_string(&json_path)?;
        let json: JsonValue = serde_json::from_str(&text)
            .map_err(|e| DshError::Config(format!("invalid {}: {e}", json_path.display())))?;
        let yaml = serde_yaml::to_value(json)
            .map_err(|e| DshError::Config(format!("convert mcp.json: {e}")))?;
        let servers = yaml
            .get("servers")
            .or_else(|| yaml.get("mcpServers"))
            .cloned()
            .unwrap_or(serde_yaml::Value::Null);
        collect_servers(&servers, &mut by_name)?;
    }

    for file in ["cordis.yml", "cordis.patch.yml"] {
        let path = home.join("profiles").join(profile).join(file);
        if !path.exists() {
            continue;
        }
        let text = std::fs::read_to_string(&path)?;
        let doc: serde_yaml::Value = serde_yaml::from_str(&text)
            .map_err(|e| DshError::Config(format!("invalid {}: {e}", path.display())))?;
        collect_from_rows(&doc, &mut by_name)?;
    }

    Ok(by_name.into_values().collect())
}

fn collect_from_rows(
    doc: &serde_yaml::Value,
    out: &mut BTreeMap<String, McpServerConfig>,
) -> Result<()> {
    let serde_yaml::Value::Sequence(rows) = doc else {
        return Ok(());
    };
    for row in rows {
        let Some(id) = row.get("id").and_then(|v| v.as_str()) else {
            continue;
        };
        let Some(config) = row.get("config") else {
            continue;
        };
        if id == "mcp-manager" {
            if let Some(servers) = config.get("servers") {
                collect_servers(servers, out)?;
            }
        } else if let Some(name) = config.get("serverName").and_then(|v| v.as_str()) {
            let disabled = row
                .get("disabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !disabled {
                if let Some(server) = parse_server(name, config)? {
                    out.insert(name.to_owned(), server);
                }
            }
        }
    }
    Ok(())
}

fn collect_servers(
    value: &serde_yaml::Value,
    out: &mut BTreeMap<String, McpServerConfig>,
) -> Result<()> {
    match value {
        serde_yaml::Value::Mapping(map) => {
            for (key, entry) in map {
                let Some(name) = key.as_str() else { continue };
                if let Some(server) = parse_server(name, entry)? {
                    out.insert(name.to_owned(), server);
                }
            }
        }
        serde_yaml::Value::Sequence(list) => {
            for entry in list {
                let Some(name) = entry.get("name").and_then(|v| v.as_str()) else {
                    continue;
                };
                if let Some(server) = parse_server(name, entry)? {
                    out.insert(name.to_owned(), server);
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn parse_server(name: &str, value: &serde_yaml::Value) -> Result<Option<McpServerConfig>> {
    if value.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
        return Ok(None);
    }
    let transport = value
        .get("transport")
        .and_then(|v| v.as_str())
        .unwrap_or("stdio");
    let headers = string_map(value.get("headers"));
    let transport = match transport {
        "stdio" => {
            let command = value
                .get("command")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    DshError::Config(format!("MCP server {name:?}: stdio requires command"))
                })?
                .to_owned();
            let args = value
                .get("args")
                .and_then(|v| v.as_sequence())
                .map(|items| {
                    items
                        .iter()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            let env = string_map(value.get("env"));
            let cwd = value.get("cwd").and_then(|v| v.as_str()).map(Into::into);
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            }
        }
        "streamable-http" | "http" => {
            let url = value
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    DshError::Config(format!("MCP server {name:?}: HTTP transport requires url"))
                })?
                .to_owned();
            McpTransportConfig::Http { url, headers }
        }
        "sse" => {
            let url = value
                .get("url")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    DshError::Config(format!("MCP server {name:?}: SSE transport requires url"))
                })?
                .to_owned();
            McpTransportConfig::Sse { url, headers }
        }
        other => {
            return Err(DshError::Config(format!(
                "MCP server {name:?}: unsupported transport {other:?}"
            )));
        }
    };
    Ok(Some(McpServerConfig {
        name: name.to_owned(),
        transport,
        enabled: true,
    }))
}

fn string_map(value: Option<&serde_yaml::Value>) -> BTreeMap<String, String> {
    value
        .and_then(|v| v.as_mapping())
        .map(|map| {
            map.iter()
                .filter_map(|(k, v)| Some((k.as_str()?.to_owned(), v.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}
