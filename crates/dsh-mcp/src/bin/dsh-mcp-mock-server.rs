//! Test-only stdio MCP server used by the dsh-mcp integration tests.

use std::io::{BufRead, Write};

use serde_json::{json, Value};

fn send(stdout: &mut impl Write, message: &Value) {
    let _ = writeln!(stdout, "{message}");
    let _ = stdout.flush();
}

fn tools_list_result() -> Value {
    json!({
        "tools": [{
            "name": "echo",
            "description": "Echo text back.",
            "inputSchema": {
                "type": "object",
                "properties": { "text": { "type": "string" } },
                "required": ["text"]
            }
        }]
    })
}

fn main() {
    eprintln!("dsh-mcp-mock-server started");
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    let mut pending_list: Option<Value> = None;
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let id = message.get("id").cloned();
        let method = message.get("method").and_then(Value::as_str);
        let params = message.get("params").cloned().unwrap_or(Value::Null);
        match method {
            Some("initialize") => send(
                &mut stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "tools": { "listChanged": false }, "resources": {}, "prompts": {} },
                        "serverInfo": { "name": "dsh-mcp-mock", "version": "0.1.0" }
                    }
                }),
            ),
            Some("ping") => send(
                &mut stdout,
                &json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "result": {} }),
            ),
            Some("tools/list") => {
                // Send a server-initiated ping and defer the list response until the client answers it.
                send(
                    &mut stdout,
                    &json!({ "jsonrpc": "2.0", "id": "mock-ping-1", "method": "ping" }),
                );
                send(
                    &mut stdout,
                    &json!({ "jsonrpc": "2.0", "method": "notifications/message", "params": { "level": "info", "data": "tools/list pending" } }),
                );
                pending_list = id;
            }
            Some("tools/call") => {
                let Some(id) = id else { continue };
                let name = params.get("name").and_then(Value::as_str).unwrap_or("");
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                match name {
                    "echo" => {
                        let text = arguments.get("text").and_then(Value::as_str).unwrap_or("");
                        send(
                            &mut stdout,
                            &json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": text }] } }),
                        );
                    }
                    "fail" => send(
                        &mut stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "result": { "content": [{ "type": "text", "text": "boom" }], "isError": true } }),
                    ),
                    "rpc_error" => send(
                        &mut stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32602, "message": "bad tool", "data": { "tool": "rpc_error" } } }),
                    ),
                    // Never answered: exercises client timeouts and cancellation.
                    "sleep" => {}
                    _ => send(
                        &mut stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32602, "message": format!("unknown tool: {name}") } }),
                    ),
                }
            }
            Some("resources/list") => send(
                &mut stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": { "resources": [{ "uri": "mock://hello", "name": "hello", "description": "A greeting", "mimeType": "text/plain" }] }
                }),
            ),
            Some("resources/read") => {
                let uri = params.get("uri").and_then(Value::as_str).unwrap_or("");
                send(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id.unwrap_or(Value::Null),
                        "result": { "contents": [{ "uri": uri, "mimeType": "text/plain", "text": "hello resource" }] }
                    }),
                );
            }
            Some("prompts/list") => send(
                &mut stdout,
                &json!({
                    "jsonrpc": "2.0",
                    "id": id.unwrap_or(Value::Null),
                    "result": {
                        "prompts": [{
                            "name": "greet",
                            "description": "Greeting prompt",
                            "arguments": [{ "name": "who", "description": "Who to greet", "required": true }]
                        }]
                    }
                }),
            ),
            Some("prompts/get") => {
                let who = params
                    .get("arguments")
                    .and_then(|arguments| arguments.get("who"))
                    .and_then(Value::as_str)
                    .unwrap_or("world");
                send(
                    &mut stdout,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id.unwrap_or(Value::Null),
                        "result": {
                            "description": "Greeting prompt",
                            "messages": [{ "role": "user", "content": { "type": "text", "text": format!("Hello, {who}!") } }]
                        }
                    }),
                );
            }
            Some("notifications/initialized") | Some("notifications/cancelled") => {}
            None => {
                // Response to the server-initiated ping: release the deferred tools/list response.
                if message.get("id").and_then(Value::as_str) == Some("mock-ping-1") {
                    if let Some(list_id) = pending_list.take() {
                        send(
                            &mut stdout,
                            &json!({ "jsonrpc": "2.0", "id": list_id, "result": tools_list_result() }),
                        );
                    }
                }
            }
            Some(other) => {
                if let Some(id) = id {
                    send(
                        &mut stdout,
                        &json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("method not found: {other}") } }),
                    );
                }
            }
        }
    }
}
