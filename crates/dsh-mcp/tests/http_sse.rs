use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use dsh_mcp::{McpClient, McpServerConfig, McpTransportConfig};
use serde_json::{json, Value};
use tokio::sync::mpsc;

fn sse_response(body: impl Into<Body>) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .header("cache-control", "no-cache")
        .body(body.into())
        .unwrap()
}

fn session_header(headers: &HeaderMap) -> Option<&str> {
    headers
        .get("mcp-session-id")
        .and_then(|value| value.to_str().ok())
}

// ---------------------------------------------------------------------------
// Streamable HTTP mock
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct HttpState {
    deleted: Arc<AtomicBool>,
    calls: Arc<Mutex<Vec<String>>>,
}

async fn http_post(
    State(state): State<HttpState>,
    headers: HeaderMap,
    Json(message): Json<Value>,
) -> Response {
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    state.calls.lock().unwrap().push(method.clone());
    let id = message.get("id").cloned();
    match method.as_str() {
        "initialize" => {
            let mut response = Json(json!({
                "jsonrpc": "2.0",
                "id": id.unwrap(),
                "result": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "mock-http", "version": "1.0.0" }
                }
            }))
            .into_response();
            response
                .headers_mut()
                .insert("mcp-session-id", "test-session-42".parse().unwrap());
            response
        }
        "notifications/initialized" => {
            assert_eq!(session_header(&headers), Some("test-session-42"));
            StatusCode::ACCEPTED.into_response()
        }
        "tools/list" => {
            assert_eq!(session_header(&headers), Some("test-session-42"));
            assert_eq!(
                headers
                    .get("mcp-protocol-version")
                    .and_then(|value| value.to_str().ok()),
                Some("2025-03-26")
            );
            let result = json!({
                "tools": [{ "name": "echo", "description": "Echo text.", "inputSchema": { "type": "object" } }]
            });
            let body = format!(
                ": keep-alive\n\nevent: message\ndata: {}\n\n",
                json!({ "jsonrpc": "2.0", "id": id.unwrap(), "result": result })
            );
            sse_response(body)
        }
        "tools/call" => {
            let text = message["params"]["arguments"]["text"]
                .as_str()
                .unwrap_or("")
                .to_string();
            Json(json!({
                "jsonrpc": "2.0",
                "id": id.unwrap(),
                "result": { "content": [{ "type": "text", "text": text }] }
            }))
            .into_response()
        }
        _ => {
            let id = id.unwrap_or(Value::Null);
            Json(json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "method not found" } })).into_response()
        }
    }
}

async fn http_delete(State(state): State<HttpState>, headers: HeaderMap) -> StatusCode {
    if session_header(&headers) == Some("test-session-42") {
        state.deleted.store(true, Ordering::SeqCst);
        StatusCode::NO_CONTENT
    } else {
        StatusCode::BAD_REQUEST
    }
}

#[tokio::test]
async fn streamable_http_uses_session_header_json_and_sse_responses() {
    let state = HttpState::default();
    let app = Router::new()
        .route("/mcp", post(http_post).delete(http_delete))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let config = McpServerConfig::new(
        "http-mock",
        McpTransportConfig::Http {
            url: format!("http://{address}/mcp"),
            headers: BTreeMap::new(),
        },
    );
    let client = McpClient::connect(config)
        .await
        .expect("connect over streamable HTTP");
    assert_eq!(client.protocol_version(), "2025-03-26");

    let tools = client
        .list_tools()
        .await
        .expect("tools/list via SSE response");
    assert_eq!(tools[0].name, "echo");
    let called = client
        .call_tool("echo", json!({ "text": "over http" }))
        .await
        .expect("tools/call via JSON response");
    assert_eq!(called.text(), "over http");

    client.shutdown().await.expect("shutdown");
    assert!(
        state.deleted.load(Ordering::SeqCst),
        "shutdown must DELETE the session"
    );
    assert_eq!(
        state.calls.lock().unwrap().as_slice(),
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call"
        ]
    );
    let after = client
        .list_tools()
        .await
        .expect_err("requests after shutdown must fail");
    assert!(after.to_string().contains("shut down"), "{after}");
    server.abort();
}

#[tokio::test]
async fn streamable_http_maps_http_errors_to_mcp_errors() {
    let app = Router::new().route(
        "/mcp",
        post(|| async { (StatusCode::INTERNAL_SERVER_ERROR, "server exploded") }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let config = McpServerConfig::new(
        "http-fail",
        McpTransportConfig::Http {
            url: format!("http://{address}/mcp"),
            headers: BTreeMap::new(),
        },
    );
    let error = McpClient::connect(config)
        .await
        .expect_err("500 must fail the handshake");
    assert!(error.to_string().contains("500"), "{error}");
    assert!(error.to_string().contains("server exploded"), "{error}");
    server.abort();
}

// ---------------------------------------------------------------------------
// Legacy SSE mock
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct SseState {
    sender: Arc<Mutex<Option<mpsc::UnboundedSender<String>>>>,
    posted: Arc<Mutex<Vec<String>>>,
}

async fn sse_get(State(state): State<SseState>) -> Response {
    let (sender, receiver) = mpsc::unbounded_channel::<String>();
    *state.sender.lock().unwrap() = Some(sender);
    let _ = state
        .sender
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .send("event: endpoint\ndata: /messages?sessionId=legacy-1\n\n".to_string());
    let stream = futures_util::stream::unfold(receiver, |mut receiver| async move {
        receiver
            .recv()
            .await
            .map(|line| (Ok::<String, Infallible>(line), receiver))
    });
    sse_response(Body::from_stream(stream))
}

async fn sse_post(State(state): State<SseState>, Json(message): Json<Value>) -> StatusCode {
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    state.posted.lock().unwrap().push(method.clone());
    if let Some(id) = message.get("id").cloned() {
        let result = match method.as_str() {
            "initialize" => json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "mock-sse", "version": "1.0.0" }
            }),
            "tools/list" => json!({
                "tools": [{ "name": "echo", "description": "Echo text.", "inputSchema": { "type": "object" } }]
            }),
            "tools/call" => {
                let text = message["params"]["arguments"]["text"]
                    .as_str()
                    .unwrap_or("")
                    .to_string();
                json!({ "content": [{ "type": "text", "text": text }] })
            }
            _ => {
                let sender = state.sender.lock().unwrap().clone();
                if let Some(sender) = sender {
                    let _ = sender.send(format!(
                        "event: message\ndata: {}\n\n",
                        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": "method not found" } })
                    ));
                }
                return StatusCode::ACCEPTED;
            }
        };
        if let Some(sender) = state.sender.lock().unwrap().clone() {
            let _ = sender.send(format!(
                "event: message\ndata: {}\n\n",
                json!({ "jsonrpc": "2.0", "id": id, "result": result })
            ));
        }
    }
    StatusCode::ACCEPTED
}

#[tokio::test]
async fn legacy_sse_announces_endpoint_and_correlates_responses() {
    let state = SseState::default();
    let app = Router::new()
        .route("/sse", get(sse_get))
        .route("/messages", post(sse_post))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let config = McpServerConfig::new(
        "sse-mock",
        McpTransportConfig::Sse {
            url: format!("http://{address}/sse"),
            headers: BTreeMap::new(),
        },
    );
    let client = McpClient::connect(config)
        .await
        .expect("connect over legacy SSE");
    assert_eq!(client.protocol_version(), "2024-11-05");
    let tools = client.list_tools().await.expect("tools/list over SSE");
    assert_eq!(tools[0].name, "echo");
    let called = client
        .call_tool("echo", json!({ "text": "over sse" }))
        .await
        .expect("tools/call over SSE");
    assert_eq!(called.text(), "over sse");
    client.shutdown().await.expect("shutdown");
    assert_eq!(
        state.posted.lock().unwrap().as_slice(),
        [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "tools/call"
        ]
    );
    let after = client
        .list_tools()
        .await
        .expect_err("requests after shutdown must fail");
    assert!(after.to_string().contains("shut down"), "{after}");
    server.abort();
}

#[tokio::test]
async fn legacy_sse_rejects_cross_origin_endpoint() {
    let app = Router::new().route(
        "/sse",
        get(|| async { sse_response("event: endpoint\ndata: http://evil.example/messages\n\n") }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let config = McpServerConfig::new(
        "sse-evil",
        McpTransportConfig::Sse {
            url: format!("http://{address}/sse"),
            headers: BTreeMap::new(),
        },
    );
    let error = McpClient::connect(config)
        .await
        .expect_err("cross-origin endpoint must be rejected");
    assert!(error.to_string().contains("same-origin"), "{error}");
    server.abort();
}
