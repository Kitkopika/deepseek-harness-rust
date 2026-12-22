use std::collections::BTreeMap;
use std::time::Duration;

use dsh_core::DshError;
use dsh_mcp::{McpClient, McpServerConfig, McpTransportConfig};
use serde_json::json;

fn mock_config() -> McpServerConfig {
    McpServerConfig::new(
        "mock",
        McpTransportConfig::Stdio {
            command: env!("CARGO_BIN_EXE_dsh-mcp-mock-server").to_string(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
        },
    )
}

#[tokio::test]
async fn stdio_handshake_tools_resources_prompts_and_shutdown() {
    let client = McpClient::connect(mock_config())
        .await
        .expect("connect to mock stdio server");
    assert_eq!(client.server_name(), "mock");
    assert_eq!(client.protocol_version(), "2025-03-26");
    assert_eq!(
        client.server_info().and_then(|info| info["name"].as_str()),
        Some("dsh-mcp-mock")
    );

    // tools/list also exercises a server-initiated ping (the mock defers its reply until ping is answered).
    let tools = client.list_tools().await.expect("list tools");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name, "echo");
    let definitions = client
        .list_tool_definitions()
        .await
        .expect("tool definitions");
    assert_eq!(definitions[0].name, "echo");
    assert_eq!(definitions[0].description, "Echo text back.");
    assert_eq!(definitions[0].parameters["required"], json!(["text"]));

    let echoed = client
        .call_tool("echo", json!({ "text": "hello mcp" }))
        .await
        .expect("echo");
    assert!(!echoed.is_error);
    assert_eq!(echoed.text(), "hello mcp");

    let failed = client
        .call_tool("fail", json!({}))
        .await
        .expect("tool error result");
    assert!(failed.is_error);
    assert_eq!(failed.text(), "boom");

    let error = client
        .call_tool("rpc_error", json!({}))
        .await
        .expect_err("JSON-RPC error");
    assert!(
        matches!(error, DshError::Mcp(_)),
        "unexpected error: {error:?}"
    );
    assert!(error.to_string().contains("bad tool"), "{error}");
    assert!(error.to_string().contains("invalid params"), "{error}");

    let resources = client.list_resources().await.expect("list resources");
    assert_eq!(resources[0].uri, "mock://hello");
    assert_eq!(resources[0].mime_type.as_deref(), Some("text/plain"));
    let contents = client
        .read_resource("mock://hello")
        .await
        .expect("read resource");
    assert_eq!(contents[0].text.as_deref(), Some("hello resource"));

    let prompts = client.list_prompts().await.expect("list prompts");
    assert_eq!(prompts[0].name, "greet");
    assert_eq!(prompts[0].arguments[0].name, "who");
    let arguments = serde_json::Map::from_iter([("who".to_string(), json!("Rust"))]);
    let prompt = client
        .get_prompt("greet", Some(&arguments))
        .await
        .expect("get prompt");
    assert_eq!(prompt.messages[0].content.text(), Some("Hello, Rust!"));

    client.shutdown().await.expect("shutdown");
    let after = client
        .list_tools()
        .await
        .expect_err("requests after shutdown must fail");
    assert!(after.to_string().contains("shut down"), "{after}");
}

#[tokio::test]
async fn stdio_timeout_is_reported_and_connection_stays_usable() {
    let client = McpClient::connect_with_timeout(mock_config(), Duration::from_millis(800))
        .await
        .expect("connect");
    let error = client
        .call_tool("sleep", json!({}))
        .await
        .expect_err("sleep must time out");
    assert!(error.to_string().contains("timed out"), "{error}");
    let echoed = client
        .call_tool("echo", json!({ "text": "still alive" }))
        .await
        .expect("echo after timeout");
    assert_eq!(echoed.text(), "still alive");
    client.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn disabled_server_config_is_rejected() {
    let mut config = mock_config();
    config.enabled = false;
    let error = McpClient::connect(config)
        .await
        .expect_err("disabled server");
    assert!(
        matches!(error, DshError::Config(_)),
        "unexpected error: {error:?}"
    );
    assert!(error.to_string().contains("disabled"), "{error}");
}

#[tokio::test]
async fn missing_stdio_command_is_reported() {
    let config = McpServerConfig::new(
        "missing",
        McpTransportConfig::Stdio {
            command: "dsh-mcp-definitely-not-a-real-command".into(),
            args: Vec::new(),
            env: BTreeMap::new(),
            cwd: None,
        },
    );
    let error = McpClient::connect(config)
        .await
        .expect_err("missing command");
    assert!(
        error
            .to_string()
            .contains("failed to spawn MCP server 'missing'"),
        "{error}"
    );
}
