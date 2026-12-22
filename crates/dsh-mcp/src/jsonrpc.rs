//! JSON-RPC 2.0 message types, error mapping and the SSE event parser.

use dsh_core::{DshError, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const JSONRPC_VERSION: &str = "2.0";

/// JSON-RPC error object carried by an error response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    /// Map a JSON-RPC error response into the harness error type.
    pub fn to_dsh_error(&self) -> DshError {
        let kind = match self.code {
            -32700 => "parse error",
            -32600 => "invalid request",
            -32601 => "method not found",
            -32602 => "invalid params",
            -32603 => "internal error",
            _ => "server error",
        };
        let data = self
            .data
            .as_ref()
            .map(|value| format!(": {value}"))
            .unwrap_or_default();
        DshError::Mcp(format!(
            "JSON-RPC {kind} ({}): {}{}",
            self.code, self.message, data
        ))
    }
}

/// One decoded JSON-RPC message.
#[derive(Debug, Clone, PartialEq)]
pub enum RpcMessage {
    Request {
        id: Value,
        method: String,
        params: Option<Value>,
    },
    Notification {
        method: String,
        params: Option<Value>,
    },
    Response {
        id: Value,
        result: Value,
    },
    Error {
        id: Value,
        error: RpcError,
    },
}

fn invalid(message: impl Into<String>) -> DshError {
    DshError::Protocol(format!("invalid JSON-RPC message: {}", message.into()))
}

/// Decode a single message or a JSON-RPC batch into individual messages.
pub fn parse_messages(value: Value) -> Result<Vec<RpcMessage>> {
    match value {
        Value::Array(items) => {
            if items.is_empty() {
                return Err(invalid("empty batch"));
            }
            items.into_iter().map(parse_message).collect()
        }
        other => Ok(vec![parse_message(other)?]),
    }
}

/// Decode one JSON-RPC message object.
pub fn parse_message(value: Value) -> Result<RpcMessage> {
    let Some(object) = value.as_object() else {
        return Err(invalid("expected an object"));
    };
    if object.get("jsonrpc").and_then(Value::as_str) != Some(JSONRPC_VERSION) {
        return Err(invalid("jsonrpc must be \"2.0\""));
    }
    let id = object.get("id").cloned();
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .map(str::to_owned);
    match (id, method) {
        (Some(id), Some(method)) => Ok(RpcMessage::Request {
            id,
            method,
            params: object.get("params").cloned(),
        }),
        (None, Some(method)) => Ok(RpcMessage::Notification {
            method,
            params: object.get("params").cloned(),
        }),
        (Some(id), None) => {
            if let Some(error) = object.get("error") {
                let error: RpcError = serde_json::from_value(error.clone())
                    .map_err(|e| invalid(format!("malformed error object: {e}")))?;
                Ok(RpcMessage::Error { id, error })
            } else if let Some(result) = object.get("result") {
                Ok(RpcMessage::Response {
                    id,
                    result: result.clone(),
                })
            } else {
                Err(invalid("response has neither result nor error"))
            }
        }
        (None, None) => Err(invalid("message has neither method nor id")),
    }
}

/// Outgoing request object.
pub fn request_message(id: u64, method: &str, params: Option<Value>) -> Value {
    let mut message = json!({ "jsonrpc": JSONRPC_VERSION, "id": id, "method": method });
    if let Some(params) = params {
        message["params"] = params;
    }
    message
}

/// Outgoing notification object (no id).
pub fn notification_message(method: &str, params: Option<Value>) -> Value {
    let mut message = json!({ "jsonrpc": JSONRPC_VERSION, "method": method });
    if let Some(params) = params {
        message["params"] = params;
    }
    message
}

pub fn response_ok(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": JSONRPC_VERSION, "id": id, "result": result })
}

pub fn response_error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": JSONRPC_VERSION, "id": id, "error": { "code": code, "message": message } })
}

/// MCP cancellation notification for a client request.
pub fn cancelled_notification(id: u64, reason: &str) -> Value {
    notification_message(
        "notifications/cancelled",
        Some(json!({ "requestId": id, "reason": reason })),
    )
}

/// Reply to a server-initiated request. Only `ping` is supported; everything else is method-not-found.
pub fn reply_to_server_request(id: &Value, method: &str, _params: Option<&Value>) -> Value {
    match method {
        "ping" => response_ok(id, json!({})),
        other => response_error(id, -32601, &format!("method not found: {other}")),
    }
}

/// Numeric request id used by this client; non-numeric ids never match a pending request.
pub fn id_as_u64(id: &Value) -> Option<u64> {
    id.as_u64()
        .or_else(|| id.as_str().and_then(|s| s.parse().ok()))
}

/// One parsed Server-Sent Event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: String,
    pub data: String,
    pub id: Option<String>,
}

/// Incremental SSE parser over byte chunks. Enforces a maximum buffered event size.
pub struct SseParser {
    max_bytes: usize,
    buf: Vec<u8>,
    event: String,
    data: String,
    id: Option<String>,
    skip_lf: bool,
}

impl Default for SseParser {
    fn default() -> Self {
        Self::new()
    }
}

impl SseParser {
    pub fn new() -> Self {
        Self::with_limit(crate::MAX_MESSAGE_BYTES)
    }

    pub fn with_limit(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            buf: Vec::new(),
            event: "message".to_string(),
            data: String::new(),
            id: None,
            skip_lf: false,
        }
    }

    /// Feed a chunk of bytes and return every event completed by it.
    pub fn push(&mut self, mut chunk: &[u8]) -> Result<Vec<SseEvent>> {
        if self.skip_lf {
            if chunk.first() == Some(&b'\n') {
                chunk = &chunk[1..];
            }
            self.skip_lf = false;
        }
        self.buf.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(pos) = self.buf.iter().position(|b| *b == b'\n' || *b == b'\r') {
            let mut consume = pos + 1;
            if self.buf[pos] == b'\r' {
                if pos + 1 == self.buf.len() {
                    self.skip_lf = true;
                } else if self.buf[pos + 1] == b'\n' {
                    consume += 1;
                }
            }
            let line = self.buf[..pos].to_vec();
            self.buf.drain(..consume);
            if let Some(event) = self.process_line(&line)? {
                events.push(event);
            }
        }
        if self.buf.len() > self.max_bytes {
            return Err(self.too_large());
        }
        Ok(events)
    }

    fn too_large(&self) -> DshError {
        DshError::Protocol(format!(
            "SSE event exceeds the {} byte limit",
            self.max_bytes
        ))
    }

    fn process_line(&mut self, line: &[u8]) -> Result<Option<SseEvent>> {
        if line.len() > self.max_bytes {
            return Err(self.too_large());
        }
        let line = std::str::from_utf8(line)
            .map_err(|e| DshError::Protocol(format!("SSE line is not valid UTF-8: {e}")))?;
        if line.is_empty() {
            let event = if self.data.is_empty() {
                None
            } else {
                if self.data.ends_with('\n') {
                    self.data.pop();
                }
                Some(SseEvent {
                    event: std::mem::replace(&mut self.event, "message".to_string()),
                    data: std::mem::take(&mut self.data),
                    id: self.id.clone(),
                })
            };
            self.event = "message".to_string();
            self.data.clear();
            return Ok(event);
        }
        if line.starts_with(':') {
            return Ok(None);
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = value.to_string(),
            "data" => {
                if self.data.len() + value.len() + 1 > self.max_bytes {
                    return Err(self.too_large());
                }
                self.data.push_str(value);
                self.data.push('\n');
            }
            "id" if !value.contains('\0') => self.id = Some(value.to_string()),
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_roundtrip_preserves_fields() {
        let raw = request_message(7, "tools/call", Some(json!({"name": "echo"})));
        assert_eq!(raw["jsonrpc"], "2.0");
        assert_eq!(raw["id"], 7);
        assert_eq!(raw["method"], "tools/call");
        assert_eq!(raw["params"]["name"], "echo");
        let decoded = parse_message(serde_json::from_value(raw).unwrap()).unwrap();
        assert_eq!(
            decoded,
            RpcMessage::Request {
                id: json!(7),
                method: "tools/call".into(),
                params: Some(json!({"name": "echo"}))
            }
        );
    }

    #[test]
    fn notification_has_no_id_or_params_when_empty() {
        let raw = notification_message("notifications/initialized", None);
        assert_eq!(
            raw,
            json!({"jsonrpc": "2.0", "method": "notifications/initialized"})
        );
        assert_eq!(
            parse_message(raw).unwrap(),
            RpcMessage::Notification {
                method: "notifications/initialized".into(),
                params: None
            }
        );
    }

    #[test]
    fn decodes_result_error_and_server_request() {
        let ok =
            parse_message(json!({"jsonrpc": "2.0", "id": 1, "result": {"tools": []}})).unwrap();
        assert_eq!(
            ok,
            RpcMessage::Response {
                id: json!(1),
                result: json!({"tools": []})
            }
        );
        let err = parse_message(
            json!({"jsonrpc": "2.0", "id": "a", "error": {"code": -32601, "message": "nope"}}),
        )
        .unwrap();
        assert!(matches!(err, RpcMessage::Error { error, .. } if error.code == -32601));
        let req = parse_message(json!({"jsonrpc": "2.0", "id": 9, "method": "ping"})).unwrap();
        assert_eq!(
            req,
            RpcMessage::Request {
                id: json!(9),
                method: "ping".into(),
                params: None
            }
        );
    }

    #[test]
    fn batch_flattens_and_malformed_messages_fail() {
        let batch = json!([
            {"jsonrpc": "2.0", "id": 1, "result": {}},
            {"jsonrpc": "2.0", "method": "notifications/message", "params": {"data": "hi"}}
        ]);
        assert_eq!(parse_messages(batch).unwrap().len(), 2);
        assert!(parse_message(json!({"jsonrpc": "1.0", "id": 1, "result": {}})).is_err());
        assert!(parse_message(json!({"jsonrpc": "2.0", "id": 1})).is_err());
        assert!(parse_message(json!({"jsonrpc": "2.0"})).is_err());
        assert!(parse_messages(json!([])).is_err());
    }

    #[test]
    fn rpc_error_maps_to_mcp_error_with_code_and_message() {
        let err = RpcError {
            code: -32602,
            message: "bad tool".into(),
            data: Some(json!({"field": "name"})),
        };
        let mapped = err.to_dsh_error();
        assert_eq!(mapped.code(), "mcp/error");
        let text = mapped.to_string();
        assert!(text.contains("invalid params"), "{text}");
        assert!(text.contains("-32602"), "{text}");
        assert!(text.contains("bad tool"), "{text}");
        assert!(text.contains("field"), "{text}");
        assert!(RpcError::new(-32000, "boom")
            .to_dsh_error()
            .to_string()
            .contains("server error (-32000): boom"));
    }

    #[test]
    fn server_ping_is_answered_and_unknown_requests_are_rejected() {
        let id = json!("srv-1");
        assert_eq!(
            reply_to_server_request(&id, "ping", None),
            json!({"jsonrpc": "2.0", "id": "srv-1", "result": {}})
        );
        let unknown = reply_to_server_request(&id, "roots/list", None);
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn sse_parses_named_events_and_multiline_data() {
        let mut parser = SseParser::new();
        let events = parser
            .push(b"event: endpoint\ndata: /messages?sessionId=abc\n\n")
            .unwrap();
        assert_eq!(
            events,
            vec![SseEvent {
                event: "endpoint".into(),
                data: "/messages?sessionId=abc".into(),
                id: None
            }]
        );
        let events = parser
            .push(b": keep-alive\n\ndata: line1\ndata: line2\n\n")
            .unwrap();
        assert_eq!(
            events,
            vec![SseEvent {
                event: "message".into(),
                data: "line1\nline2".into(),
                id: None
            }]
        );
    }

    #[test]
    fn sse_handles_split_chunks_crlf_and_multiple_events() {
        let mut parser = SseParser::new();
        assert!(parser.push(b"data: hel").unwrap().is_empty());
        let events = parser.push(b"lo\r").unwrap();
        assert!(events.is_empty());
        let events = parser
            .push(b"\ndata: second\r\n\r\ndata: third\n\n")
            .unwrap();
        assert_eq!(
            events,
            vec![
                SseEvent {
                    event: "message".into(),
                    data: "hello\nsecond".into(),
                    id: None
                },
                SseEvent {
                    event: "message".into(),
                    data: "third".into(),
                    id: None
                },
            ]
        );
    }

    #[test]
    fn sse_skips_events_without_data_and_reports_id() {
        let mut parser = SseParser::new();
        assert!(parser.push(b"event: ping\n\n").unwrap().is_empty());
        let events = parser.push(b"id: 4\ndata: x\n\n").unwrap();
        assert_eq!(events[0].id.as_deref(), Some("4"));
        assert_eq!(events[0].data, "x");
    }

    #[test]
    fn sse_rejects_oversized_events() {
        let mut parser = SseParser::with_limit(16);
        let err = parser.push(b"data: 01234567890123456789").unwrap_err();
        assert!(err.to_string().contains("exceeds"), "{err}");
        let mut parser = SseParser::with_limit(16);
        assert!(
            parser.push(b"data: 1\n\ndata: 2\n\n").is_ok(),
            "multiple small events fit one chunk"
        );
        let mut parser = SseParser::with_limit(16);
        assert!(parser
            .push(b"data: 0123456789\ndata: 0123456789\n\n")
            .is_err());
    }
}
