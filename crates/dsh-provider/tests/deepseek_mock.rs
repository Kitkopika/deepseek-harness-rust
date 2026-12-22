//! Mock-server tests for the DeepSeek Messages adapter: wire format, streaming, retries and failures.

use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{get, post};
use axum::Router;
use dsh_core::{
    ChatMessage, ContentBlock, DshError, LlmRequest, ProviderConfig, Result as DshResult, Role,
    StreamEvent, ToolDefinition, Usage,
};
use dsh_provider::{DeepSeekProvider, LanguageModel};
use futures_util::StreamExt;
use serde_json::{json, Value};

#[derive(Clone)]
struct RecordedRequest {
    headers: HeaderMap,
    body: Value,
}

#[derive(Clone)]
struct Reply {
    status: StatusCode,
    content_type: &'static str,
    headers: Vec<(&'static str, String)>,
    chunks: Vec<Vec<u8>>,
    delay_before_headers: Duration,
}

impl Reply {
    fn new(status: u16, content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        Self {
            status: StatusCode::from_u16(status).unwrap(),
            content_type,
            headers: Vec::new(),
            chunks: vec![body.into()],
            delay_before_headers: Duration::ZERO,
        }
    }
    fn sse(body: impl Into<String>) -> Self {
        Self::new(200, "text/event-stream", body.into().into_bytes())
    }
    fn sse_chunks(chunks: Vec<Vec<u8>>) -> Self {
        Self {
            status: StatusCode::OK,
            content_type: "text/event-stream",
            headers: Vec::new(),
            chunks,
            delay_before_headers: Duration::ZERO,
        }
    }
    fn json(status: u16, body: Value) -> Self {
        Self::new(
            status,
            "application/json",
            serde_json::to_vec(&body).unwrap(),
        )
    }
    fn header(mut self, name: &'static str, value: &str) -> Self {
        self.headers.push((name, value.to_owned()));
        self
    }
    fn delayed(mut self, delay: Duration) -> Self {
        self.delay_before_headers = delay;
        self
    }
    fn into_response(self) -> Response {
        let mut builder = Response::builder()
            .status(self.status)
            .header("content-type", self.content_type);
        for (name, value) in &self.headers {
            builder = builder.header(*name, value);
        }
        let stream = futures_util::stream::iter(
            self.chunks
                .into_iter()
                .map(|chunk| Ok::<Bytes, Infallible>(Bytes::from(chunk))),
        );
        builder.body(Body::from_stream(stream)).unwrap()
    }
}

struct MockState {
    replies: Mutex<VecDeque<Reply>>,
    requests: Mutex<Vec<RecordedRequest>>,
}

#[derive(Clone)]
struct MockServer {
    base_url: String,
    state: Arc<MockState>,
}

impl MockServer {
    async fn start(replies: Vec<Reply>) -> Self {
        let state = Arc::new(MockState {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .route("/v1/messages", post(handle_messages))
            .route("/v1/models", get(handle_models))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base_url: format!("http://{addr}"),
            state,
        }
    }

    fn attempts(&self) -> usize {
        self.state.requests.lock().unwrap().len()
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.state.requests.lock().unwrap().clone()
    }

    fn only_request(&self) -> RecordedRequest {
        let requests = self.requests();
        assert_eq!(requests.len(), 1, "expected exactly one request");
        requests[0].clone()
    }
}

async fn record_and_reply(state: &Arc<MockState>, headers: HeaderMap, body: Value) -> Response {
    state
        .requests
        .lock()
        .unwrap()
        .push(RecordedRequest { headers, body });
    let reply = state.replies.lock().unwrap().pop_front();
    match reply {
        Some(reply) => {
            if !reply.delay_before_headers.is_zero() {
                tokio::time::sleep(reply.delay_before_headers).await;
            }
            reply.into_response()
        }
        None => Reply::json(
            500,
            json!({"error": {"type": "api_error", "message": "no reply queued"}}),
        )
        .into_response(),
    }
}

async fn handle_messages(
    State(state): State<Arc<MockState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let parsed = serde_json::from_slice(&body).unwrap_or(Value::Null);
    record_and_reply(&state, headers, parsed).await
}

async fn handle_models(State(state): State<Arc<MockState>>, headers: HeaderMap) -> Response {
    record_and_reply(&state, headers, Value::Null).await
}

fn sse(events: &[Value]) -> String {
    let mut out = String::new();
    for event in events {
        let kind = event
            .get("type")
            .and_then(Value::as_str)
            .expect("event type");
        out.push_str(&format!(
            "event: {kind}\ndata: {}\n\n",
            serde_json::to_string(event).unwrap()
        ));
    }
    out
}

fn message_start() -> Value {
    json!({
        "type": "message_start",
        "message": {
            "id": "msg_1", "type": "message", "role": "assistant", "model": "deepseek-flash",
            "content": [], "stop_reason": null,
            "usage": {"input_tokens": 12, "output_tokens": 1, "cache_read_input_tokens": 30, "cache_creation_input_tokens": 7}
        }
    })
}

fn simple_text_sse(text: &str) -> String {
    sse(&[
        json!({"type":"message_start","message":{"id":"msg_x","type":"message","role":"assistant","model":"deepseek-flash","content":[],"stop_reason":null,"usage":{"input_tokens":3,"output_tokens":0}}}),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":2}}),
        json!({"type":"message_stop"}),
    ])
}

fn provider_config(server: &MockServer, api_key: Option<&str>) -> ProviderConfig {
    ProviderConfig {
        name: "test".into(),
        base_url: server.base_url.clone(),
        api_key: api_key.map(str::to_owned),
        model: "deepseek-flash".into(),
        reasoning_effort: "high".into(),
        max_tokens: 2048,
        stream_idle_timeout_secs: 5,
        max_retries: 2,
        ..ProviderConfig::default()
    }
}

fn provider(server: &MockServer, api_key: Option<&str>) -> DeepSeekProvider {
    DeepSeekProvider::new(provider_config(server, api_key)).unwrap()
}

fn request(stream: bool) -> LlmRequest {
    LlmRequest {
        model: "deepseek-flash".into(),
        system: vec!["You are a test harness.".into()],
        messages: vec![ChatMessage::user("hi")],
        tools: Vec::new(),
        max_tokens: 1024,
        reasoning_effort: None,
        temperature: None,
        stream,
    }
}

async fn collect(
    mut stream: futures_util::stream::BoxStream<'static, DshResult<StreamEvent>>,
) -> Vec<DshResult<StreamEvent>> {
    let mut items = Vec::new();
    while let Some(item) = stream.next().await {
        items.push(item);
    }
    items
}

fn provider_code(error: &DshError) -> &str {
    match error {
        DshError::Provider { code, .. } => code,
        other => panic!("expected a provider error, got {other:?}"),
    }
}

fn last_error(items: &[DshResult<StreamEvent>]) -> &DshError {
    match items.last() {
        Some(Err(error)) => error,
        other => panic!("expected a terminal error, got {other:?}"),
    }
}

#[tokio::test]
async fn fragmented_sse_streams_reasoning_text_two_tool_calls_and_cache_usage() {
    let events = [
        message_start(),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"Let me","signature":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":" think"}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"opaque-sig"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"ping"}),
        json!({"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Hello"}}),
        json!({"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":" 你好"}}),
        json!({"type":"content_block_stop","index":1}),
        json!({"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"call_a","name":"read","input":{}}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
        json!({"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":" \"a.txt\"}"}}),
        json!({"type":"content_block_stop","index":2}),
        json!({"type":"content_block_start","index":3,"content_block":{"type":"tool_use","id":"call_b","name":"write","input":{}}}),
        json!({"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":"{\"path\":\"b.txt\""}}),
        json!({"type":"content_block_delta","index":3,"delta":{"type":"input_json_delta","partial_json":",\"content\":\"hi\"}"}}),
        json!({"type":"content_block_stop","index":3}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":5}}),
        json!({"type":"message_stop"}),
    ];
    let payload = sse(&events).into_bytes();
    // 5-byte chunks split UTF-8 sequences, CRLF-free event lines and JSON tokens across reads.
    let chunks: Vec<Vec<u8>> = payload.chunks(5).map(<[u8]>::to_vec).collect();
    let server = MockServer::start(vec![Reply::sse_chunks(chunks)]).await;

    let stream = provider(&server, Some("sk-test-key"))
        .stream(request(true))
        .await
        .expect("request accepted");
    let items = collect(stream).await;
    let actual: Vec<StreamEvent> = items
        .into_iter()
        .map(|item| item.expect("no provider error"))
        .collect();
    let expected = vec![
        StreamEvent::ReasoningDelta("Let me".into()),
        StreamEvent::ReasoningDelta(" think".into()),
        StreamEvent::ReasoningSignature("opaque-sig".into()),
        StreamEvent::TextDelta("Hello".into()),
        StreamEvent::TextDelta(" 你好".into()),
        StreamEvent::ToolCallStart {
            index: 2,
            id: "call_a".into(),
            name: "read".into(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 2,
            delta: "{\"path\":".into(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 2,
            delta: " \"a.txt\"}".into(),
        },
        StreamEvent::ToolCallEnd { index: 2 },
        StreamEvent::ToolCallStart {
            index: 3,
            id: "call_b".into(),
            name: "write".into(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 3,
            delta: "{\"path\":\"b.txt\"".into(),
        },
        StreamEvent::ToolCallArgsDelta {
            index: 3,
            delta: ",\"content\":\"hi\"}".into(),
        },
        StreamEvent::ToolCallEnd { index: 3 },
        StreamEvent::Usage(Usage {
            input_tokens: 49,
            output_tokens: 5,
            cache_read_input_tokens: 30,
            cache_creation_input_tokens: 7,
            reasoning_tokens: 0,
            total_tokens: 54,
        }),
        StreamEvent::MessageStop {
            stop_reason: Some("tool_use".into()),
        },
    ];
    assert_eq!(actual, expected);

    let recorded = server.only_request();
    assert_eq!(recorded.headers.get("x-api-key").unwrap(), "sk-test-key");
    assert_eq!(
        recorded.headers.get("anthropic-version").unwrap(),
        "2023-06-01"
    );
    assert_eq!(recorded.headers.get("accept").unwrap(), "text/event-stream");
    assert_eq!(
        recorded.headers.get("content-type").unwrap(),
        "application/json"
    );
    assert!(recorded.headers.get("authorization").is_none());
    assert_eq!(recorded.body["model"], "deepseek-flash");
    assert_eq!(recorded.body["stream"], true);
    assert_eq!(recorded.body["max_tokens"], 1024);
    assert_eq!(recorded.body["thinking"], json!({"type": "enabled"}));
    assert_eq!(recorded.body["output_config"], json!({"effort": "high"}));
    assert_eq!(recorded.body["system"], "You are a test harness.");
    assert_eq!(
        recorded.body["messages"],
        json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]}])
    );
    assert!(recorded.body.get("tools").is_none());
}

#[tokio::test]
async fn serializes_system_history_tool_results_and_signed_reasoning() {
    let server = MockServer::start(vec![Reply::sse(simple_text_sse("ok"))]).await;
    let mut req = request(true);
    req.system = vec!["top-level rule".into(), "   ".into()];
    req.reasoning_effort = Some("low".into());
    req.temperature = Some(0.2);
    req.max_tokens = 512;
    req.tools = vec![ToolDefinition {
        name: "read".into(),
        description: "Read a file".into(),
        parameters: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
    }];
    req.messages = vec![
        ChatMessage::system("history rule"),
        ChatMessage::user("do it"),
        ChatMessage::assistant(vec![
            ContentBlock::Reasoning {
                text: "unsigned thought".into(),
                signature: None,
            },
            ContentBlock::Reasoning {
                text: "signed thought".into(),
                signature: Some("sig-123".into()),
            },
            ContentBlock::Text {
                text: "Calling tools".into(),
            },
            ContentBlock::Text {
                text: String::new(),
            },
            ContentBlock::ToolCall {
                id: "call_1".into(),
                name: "read".into(),
                arguments: r#"{"path":"a.txt"}"#.into(),
            },
            ContentBlock::ToolCall {
                id: "call_2".into(),
                name: "write".into(),
                arguments: "not json".into(),
            },
        ]),
        ChatMessage::tool_result("call_1", "read", "file a"),
        ChatMessage {
            role: Role::Tool,
            content: vec![ContentBlock::text("")],
            tool_call_id: Some("call_2".into()),
            tool_name: Some("write".into()),
        },
        ChatMessage::user("thanks"),
        ChatMessage::assistant(vec![ContentBlock::text("done")]),
    ];

    let stream = provider(&server, Some("k"))
        .stream(req)
        .await
        .expect("request accepted");
    collect(stream).await.into_iter().for_each(|item| {
        item.expect("no provider error");
    });

    let body = server.only_request().body;
    assert_eq!(body["system"], "top-level rule\n\nhistory rule");
    assert_eq!(body["output_config"], json!({"effort": "low"}));
    assert_eq!(body["temperature"], 0.2);
    assert_eq!(body["max_tokens"], 512);
    assert_eq!(body["stream"], true);
    assert_eq!(
        body["tools"],
        json!([{
            "name": "read",
            "description": "Read a file",
            "input_schema": {"type": "object", "properties": {"path": {"type": "string"}}}
        }])
    );
    let messages = body["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 4, "{messages:#?}");
    assert_eq!(
        messages[0],
        json!({"role": "user", "content": [{"type": "text", "text": "do it"}]})
    );
    assert_eq!(
        messages[1],
        json!({
            "role": "assistant",
            "content": [
                {"type": "thinking", "thinking": "signed thought", "signature": "sig-123"},
                {"type": "text", "text": "Calling tools"},
                {"type": "tool_use", "id": "call_1", "name": "read", "input": {"path": "a.txt"}},
                {"type": "tool_use", "id": "call_2", "name": "write", "input": {}}
            ]
        })
    );
    assert_eq!(
        messages[2],
        json!({
            "role": "user",
            "content": [
                {"type": "tool_result", "tool_use_id": "call_1", "content": [{"type": "text", "text": "file a"}]},
                {"type": "tool_result", "tool_use_id": "call_2", "content": []},
                {"type": "text", "text": "thanks"}
            ]
        })
    );
    assert_eq!(
        messages[3],
        json!({"role": "assistant", "content": [{"type": "text", "text": "done"}]})
    );
}

#[tokio::test]
async fn reasoning_effort_off_disables_thinking_and_invalid_effort_fails_before_network() {
    let server = MockServer::start(vec![Reply::sse(simple_text_sse("ok"))]).await;
    let mut req = request(true);
    req.reasoning_effort = Some("off".into());
    let stream = provider(&server, Some("k"))
        .stream(req)
        .await
        .expect("request accepted");
    collect(stream).await.into_iter().for_each(|item| {
        item.expect("no provider error");
    });
    let body = server.only_request().body;
    assert_eq!(body["thinking"], json!({"type": "disabled"}));
    assert!(body.get("output_config").is_none());

    let server = MockServer::start(vec![]).await;
    let mut req = request(true);
    req.reasoning_effort = Some("extreme".into());
    let error = match provider(&server, Some("k")).stream(req).await {
        Err(error) => error,
        Ok(_) => panic!("expected an unsupported effort error"),
    };
    assert_eq!(provider_code(&error), "UNSUPPORTED_REASONING_EFFORT");
    assert_eq!(server.attempts(), 0);
}

#[tokio::test]
async fn non_streaming_request_translates_content_and_usage() {
    let server = MockServer::start(vec![Reply::json(
        200,
        json!({
            "id": "msg_2", "type": "message", "role": "assistant", "model": "deepseek-flash",
            "content": [
                {"type": "thinking", "thinking": "plan", "signature": "sig"},
                {"type": "text", "text": "answer"},
                {"type": "tool_use", "id": "t1", "name": "read", "input": {"path": "a"}},
                {"type": "tool_use", "id": "t2", "name": "write", "input": {"path": "b"}}
            ],
            "stop_reason": "tool_use",
            "usage": {"input_tokens": 10, "output_tokens": 7, "cache_read_input_tokens": 4, "cache_creation_input_tokens": 2}
        }),
    )])
    .await;
    let stream = provider(&server, Some("k"))
        .stream(request(false))
        .await
        .expect("request accepted");
    let actual: Vec<StreamEvent> = collect(stream)
        .await
        .into_iter()
        .map(|item| item.expect("no provider error"))
        .collect();
    assert_eq!(
        actual,
        vec![
            StreamEvent::ReasoningDelta("plan".into()),
            StreamEvent::ReasoningSignature("sig".into()),
            StreamEvent::TextDelta("answer".into()),
            StreamEvent::ToolCallStart {
                index: 2,
                id: "t1".into(),
                name: "read".into()
            },
            StreamEvent::ToolCallArgsDelta {
                index: 2,
                delta: "{\"path\":\"a\"}".into()
            },
            StreamEvent::ToolCallEnd { index: 2 },
            StreamEvent::ToolCallStart {
                index: 3,
                id: "t2".into(),
                name: "write".into()
            },
            StreamEvent::ToolCallArgsDelta {
                index: 3,
                delta: "{\"path\":\"b\"}".into()
            },
            StreamEvent::ToolCallEnd { index: 3 },
            StreamEvent::Usage(Usage {
                input_tokens: 16,
                output_tokens: 7,
                cache_read_input_tokens: 4,
                cache_creation_input_tokens: 2,
                reasoning_tokens: 0,
                total_tokens: 23,
            }),
            StreamEvent::MessageStop {
                stop_reason: Some("tool_use".into())
            },
        ]
    );
    let recorded = server.only_request();
    assert_eq!(recorded.body["stream"], false);
    assert_eq!(recorded.headers.get("accept").unwrap(), "application/json");
}

#[tokio::test]
async fn non_streaming_empty_and_refused_responses_fail() {
    for (body, expected) in [
        (
            json!({"type":"message","role":"assistant","content":[],"stop_reason":"end_turn","usage":{"input_tokens":3,"output_tokens":1}}),
            "EMPTY_RESPONSE",
        ),
        (
            json!({"type":"message","role":"assistant","content":[{"type":"text","text":"no"}],"stop_reason":"refusal","stop_details":{"explanation":"blocked input"},"usage":{"input_tokens":3,"output_tokens":1}}),
            "CONTENT_REFUSED",
        ),
        (
            json!({"type":"message","role":"assistant","content":[{"type":"tool_use","id":"x","name":"read","input":[]}],"stop_reason":"tool_use","usage":{"input_tokens":3,"output_tokens":1}}),
            "MALFORMED_RESPONSE",
        ),
    ] {
        let server = MockServer::start(vec![Reply::json(200, body)]).await;
        let error = match provider(&server, Some("k")).stream(request(false)).await {
            Err(error) => error,
            Ok(_) => panic!("expected {expected}"),
        };
        assert_eq!(provider_code(&error), expected);
    }
}

#[tokio::test]
async fn retries_503_and_429_then_succeeds() {
    let server = MockServer::start(vec![
        Reply::json(
            503,
            json!({"error": {"type": "overloaded_error", "message": "busy"}}),
        ),
        Reply::json(
            429,
            json!({"error": {"type": "rate_limit_error", "message": "slow"}}),
        )
        .header("retry-after", "0"),
        Reply::sse(simple_text_sse("recovered")),
    ])
    .await;
    let stream = provider(&server, Some("k"))
        .stream(request(true))
        .await
        .expect("retries lead to success");
    let events: Vec<StreamEvent> = collect(stream)
        .await
        .into_iter()
        .map(|item| item.expect("no provider error"))
        .collect();
    assert!(events.contains(&StreamEvent::TextDelta("recovered".into())));
    assert_eq!(
        events.last(),
        Some(&StreamEvent::MessageStop {
            stop_reason: Some("end_turn".into())
        })
    );
    assert_eq!(server.attempts(), 3);
    let requests = server.requests();
    assert_eq!(requests[0].body, requests[1].body);
    assert_eq!(requests[1].body, requests[2].body);
}

#[tokio::test]
async fn exhausted_retries_return_the_last_retryable_error() {
    let server = MockServer::start(vec![
        Reply::json(429, json!({"error": {"message": "slow"}})),
        Reply::json(429, json!({"error": {"message": "still slow"}})),
        Reply::sse(simple_text_sse("never reached")),
    ])
    .await;
    let mut config = provider_config(&server, Some("k"));
    config.max_retries = 1;
    let provider = DeepSeekProvider::new(config).unwrap();
    let error = match provider.stream(request(true)).await {
        Err(error) => error,
        Ok(_) => panic!("expected RATE_LIMIT after retries"),
    };
    assert_eq!(provider_code(&error), "RATE_LIMIT");
    assert_eq!(server.attempts(), 2);
}

#[tokio::test]
async fn client_errors_are_not_retried_and_are_classified() {
    let cases = [
        (
            400,
            json!({"type": "invalid_request_error", "message": "bad request"}),
            "INVALID_REQUEST",
        ),
        (
            400,
            json!({"type": "invalid_request_error", "message": "maximum context length exceeded"}),
            "CONTEXT_WINDOW_EXCEEDED",
        ),
        (
            401,
            json!({"type": "authentication_error", "message": "bad key"}),
            "AUTH",
        ),
        (402, json!({"message": "insufficient balance"}), "QUOTA"),
        (
            403,
            json!({"type": "permission_error", "message": "forbidden"}),
            "AUTH",
        ),
        (404, json!({"message": "not found"}), "HTTP_404"),
        (
            413,
            json!({"type": "invalid_request_error", "message": "too large"}),
            "INVALID_REQUEST",
        ),
        (
            503,
            json!({"type": "overloaded_error", "message": "busy"}),
            "SERVER",
        ),
    ];
    for (status, error, expected) in cases {
        let server = MockServer::start(vec![Reply::json(status, json!({"error": error}))]).await;
        let mut config = provider_config(&server, Some("k"));
        config.max_retries = 0;
        let provider = DeepSeekProvider::new(config).unwrap();
        let err = match provider.stream(request(true)).await {
            Err(error) => error,
            Ok(_) => panic!("expected {expected} for status {status}"),
        };
        assert_eq!(provider_code(&err), expected, "status {status}");
        assert_eq!(server.attempts(), 1, "status {status} must not retry");
    }
}

#[tokio::test]
async fn redirects_are_not_followed() {
    let target =
        MockServer::start(vec![Reply::sse(simple_text_sse("should not be reached"))]).await;
    let server = MockServer::start(vec![Reply::new(302, "text/plain", b"".to_vec())
        .header("location", &format!("{}/v1/messages", target.base_url))])
    .await;
    let error = match provider(&server, Some("k")).stream(request(true)).await {
        Err(error) => error,
        Ok(_) => panic!("redirect must fail"),
    };
    assert_eq!(provider_code(&error), "HTTP_302");
    assert_eq!(server.attempts(), 1);
    assert_eq!(target.attempts(), 0);
}

#[tokio::test]
async fn missing_or_blank_credential_fails_before_network_io() {
    for api_key in [None, Some(""), Some("   \t ")] {
        let server = MockServer::start(vec![Reply::sse(simple_text_sse("never"))]).await;
        let error = match provider(&server, api_key).stream(request(true)).await {
            Err(error) => error,
            Ok(_) => panic!("missing credential must fail"),
        };
        assert_eq!(provider_code(&error), "MISSING_CREDENTIAL");
        assert!(!error.to_string().contains("sk-"));
        assert_eq!(server.attempts(), 0);
    }
    let server = MockServer::start(vec![]).await;
    let error = match provider(&server, Some("bad\nkey"))
        .stream(request(true))
        .await
    {
        Err(error) => error,
        Ok(_) => panic!("invalid credential must fail"),
    };
    assert_eq!(provider_code(&error), "INVALID_CREDENTIAL");
    assert!(!error.to_string().contains("bad\nkey"));
    assert_eq!(server.attempts(), 0);
}

async fn run_sse(payload: impl Into<String>) -> Vec<DshResult<StreamEvent>> {
    let server = MockServer::start(vec![Reply::sse(payload)]).await;
    let stream = provider(&server, Some("k"))
        .stream(request(true))
        .await
        .expect("request accepted");
    collect(stream).await
}

#[tokio::test]
async fn malformed_sse_frames_are_protocol_errors() {
    for payload in [
        "data: not-json\n\n".to_owned(),
        "data: []\n\n".to_owned(),
        "event: ping\ndata: {\"type\":\"pong\"}\n\n".to_owned(),
        "data: {}\n\n".to_owned(),
        "data: {\"type\":\"message_start\",\"message\":{}}\n\n".to_owned(),
    ] {
        let items = run_sse(payload.clone()).await;
        assert_eq!(items.len(), 1, "{payload:?}");
        assert_eq!(
            provider_code(last_error(&items)),
            "MALFORMED_RESPONSE",
            "{payload:?}"
        );
    }
    let in_band = run_sse(sse(&[
        json!({"type":"error","error":{"type":"overloaded_error","message":"busy"}}),
    ]))
    .await;
    assert_eq!(provider_code(last_error(&in_band)), "SERVER");

    let closed = run_sse(format!(
        "{}data: {}\n\n",
        sse(&[
            message_start(),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}),
            json!({"type":"content_block_stop","index":0}),
        ]),
        json!({"type":"ping"})
    ))
    .await;
    assert_eq!(
        closed[0].as_ref().unwrap(),
        &StreamEvent::TextDelta("partial".into())
    );
    assert_eq!(provider_code(last_error(&closed)), "STREAM_CLOSED");

    let unterminated = run_sse(simple_text_sse("done").trim_end().to_owned()).await;
    assert_eq!(provider_code(last_error(&unterminated)), "STREAM_CLOSED");

    let empty = run_sse(sse(&[
        message_start(),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
        json!({"type":"message_stop"}),
    ]))
    .await;
    assert_eq!(provider_code(last_error(&empty)), "EMPTY_RESPONSE");
}

#[tokio::test]
async fn tool_argument_validation_accepts_truncated_max_tokens_but_rejects_invalid_json() {
    let invalid = sse(&[
        message_start(),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"a","name":"read","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"[]"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
        json!({"type":"message_stop"}),
    ]);
    let items = run_sse(invalid).await;
    let message = last_error(&items).to_string();
    assert_eq!(provider_code(last_error(&items)), "INVALID_TOOL_ARGUMENTS");
    assert!(message.contains("read"), "{message}");
    assert!(message.contains("[]"), "{message}");

    let truncated = sse(&[
        message_start(),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"a","name":"read","input":{}}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}}),
        json!({"type":"message_stop"}),
    ]);
    let items = run_sse(truncated).await;
    let events: Vec<StreamEvent> = items
        .into_iter()
        .map(|item| item.expect("truncated tool JSON is left to the assembler on max_tokens"))
        .collect();
    assert_eq!(
        events.last(),
        Some(&StreamEvent::MessageStop {
            stop_reason: Some("max_tokens".into())
        })
    );

    // A tool call without JSON deltas keeps its initial input object.
    let initial_only = sse(&[
        message_start(),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"a","name":"read","input":{"path":"x"}}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
        json!({"type":"message_stop"}),
    ]);
    let items = run_sse(initial_only).await;
    let events: Vec<StreamEvent> = items
        .into_iter()
        .map(|item| item.expect("valid tool call"))
        .collect();
    assert_eq!(
        events,
        vec![
            StreamEvent::ToolCallStart {
                index: 0,
                id: "a".into(),
                name: "read".into()
            },
            StreamEvent::ToolCallArgsDelta {
                index: 0,
                delta: "{\"path\":\"x\"}".into()
            },
            StreamEvent::ToolCallEnd { index: 0 },
            StreamEvent::Usage(Usage {
                input_tokens: 49,
                output_tokens: 1,
                cache_read_input_tokens: 30,
                cache_creation_input_tokens: 7,
                reasoning_tokens: 0,
                total_tokens: 50,
            }),
            StreamEvent::MessageStop {
                stop_reason: Some("tool_use".into())
            },
        ]
    );
}

#[tokio::test]
async fn refusal_reports_usage_then_fails_with_explanation() {
    let items = run_sse(sse(&[
        message_start(),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}),
        json!({"type":"content_block_stop","index":0}),
        json!({"type":"message_delta","delta":{"stop_reason":"refusal","stop_details":{"type":"refusal","explanation":"blocked: messages.1.content.0"}}}),
        json!({"type":"message_stop"}),
    ]))
    .await;
    assert_eq!(items.len(), 3, "{items:?}");
    assert_eq!(
        items[0].as_ref().unwrap(),
        &StreamEvent::TextDelta("partial".into())
    );
    assert!(matches!(items[1], Ok(StreamEvent::Usage(_))));
    let error = last_error(&items);
    assert_eq!(provider_code(error), "CONTENT_REFUSED");
    assert!(error.to_string().contains("blocked: messages.1.content.0"));
}

#[tokio::test]
async fn malformed_history_requests_fail_before_network() {
    let server = MockServer::start(vec![]).await;
    let provider = provider(&server, Some("k"));

    let mut req = request(true);
    req.messages = vec![
        ChatMessage::assistant(vec![ContentBlock::ToolCall {
            id: "call_1".into(),
            name: "read".into(),
            arguments: "{}".into(),
        }]),
        ChatMessage::user("missing tool result"),
    ];
    let error = match provider.stream(req).await {
        Err(error) => error,
        Ok(_) => panic!("unresolved tool call must fail"),
    };
    assert_eq!(provider_code(&error), "INVALID_REQUEST");

    let mut req = request(true);
    req.messages = vec![ChatMessage::tool_result("orphan", "read", "x")];
    let error = match provider.stream(req).await {
        Err(error) => error,
        Ok(_) => panic!("orphan tool result must fail"),
    };
    assert_eq!(provider_code(&error), "INVALID_REQUEST");
    assert_eq!(server.attempts(), 0);
}

async fn handler_idle_timeout(State(state): State<Arc<MockState>>, headers: HeaderMap) -> Response {
    state.requests.lock().unwrap().push(RecordedRequest {
        headers,
        body: Value::Null,
    });
    let (tx, rx) = tokio::sync::mpsc::channel::<std::result::Result<Bytes, Infallible>>(4);
    let first = sse(&[
        message_start(),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}),
    ]);
    tokio::spawn(async move {
        if tx.send(Ok(Bytes::from(first))).await.is_ok() {
            tokio::time::sleep(Duration::from_secs(10)).await;
        }
        drop(tx);
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

#[tokio::test]
async fn streaming_idle_timeout_returns_timeout_without_retrying_after_data() {
    let state = Arc::new(MockState {
        replies: Mutex::new(VecDeque::new()),
        requests: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route("/v1/messages", post(handler_idle_timeout))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let server = MockServer {
        base_url: format!("http://{addr}"),
        state: state.clone(),
    };
    let mut config = provider_config(&server, Some("k"));
    config.stream_idle_timeout_secs = 1;
    config.max_retries = 3;
    let started = Instant::now();
    let stream = DeepSeekProvider::new(config)
        .unwrap()
        .stream(request(true))
        .await
        .expect("request accepted");
    let items = collect(stream).await;
    assert_eq!(items.len(), 2, "{items:?}");
    assert_eq!(
        items[0].as_ref().unwrap(),
        &StreamEvent::TextDelta("partial".into())
    );
    assert_eq!(provider_code(last_error(&items)), "TIMEOUT");
    assert!(
        started.elapsed() >= Duration::from_millis(900),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        server.attempts(),
        1,
        "stream data arrived, so the idle timeout must not retry"
    );
}

#[tokio::test]
async fn timeout_before_response_headers_is_retried() {
    let server = MockServer::start(vec![
        Reply::sse(simple_text_sse("late")).delayed(Duration::from_millis(1500)),
        Reply::sse(simple_text_sse("on time")),
    ])
    .await;
    let mut config = provider_config(&server, Some("k"));
    config.stream_idle_timeout_secs = 1;
    config.max_retries = 1;
    let stream = DeepSeekProvider::new(config)
        .unwrap()
        .stream(request(true))
        .await
        .expect("retry after header timeout succeeds");
    let events: Vec<StreamEvent> = collect(stream)
        .await
        .into_iter()
        .map(|item| item.expect("no provider error"))
        .collect();
    assert!(events.contains(&StreamEvent::TextDelta("on time".into())));
    assert_eq!(
        server.attempts(),
        2,
        "one header timeout plus one successful retry"
    );
}

async fn handler_cancel(
    State(disconnected): State<Arc<AtomicBool>>,
    _headers: HeaderMap,
) -> Response {
    let (tx, rx) = tokio::sync::mpsc::channel::<std::result::Result<Bytes, Infallible>>(4);
    let first = sse(&[
        message_start(),
        json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"first"}}),
    ]);
    let flag = disconnected.clone();
    tokio::spawn(async move {
        if tx.send(Ok(Bytes::from(first))).await.is_err() {
            flag.store(true, Ordering::SeqCst);
            return;
        }
        for _ in 0..250 {
            tokio::time::sleep(Duration::from_millis(20)).await;
            if tx.send(Ok(Bytes::from(": keep-alive\n\n"))).await.is_err() {
                flag.store(true, Ordering::SeqCst);
                return;
            }
        }
    });
    let stream = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    Response::builder()
        .status(StatusCode::OK)
        .header("content-type", "text/event-stream")
        .body(Body::from_stream(stream))
        .unwrap()
}

#[tokio::test]
async fn dropping_the_stream_cancels_the_response_body() {
    let disconnected = Arc::new(AtomicBool::new(false));
    let state = Arc::new(MockState {
        replies: Mutex::new(VecDeque::new()),
        requests: Mutex::new(Vec::new()),
    });
    let app = Router::new()
        .route("/v1/messages", post(handler_cancel))
        .with_state(disconnected.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let server = MockServer {
        base_url: format!("http://{addr}"),
        state,
    };
    let stream = provider(&server, Some("k"))
        .stream(request(true))
        .await
        .expect("request accepted");
    let mut events = stream;
    let first = events.next().await.expect("first event").expect("no error");
    assert_eq!(first, StreamEvent::TextDelta("first".into()));
    drop(events);

    let deadline = Instant::now() + Duration::from_secs(2);
    while !disconnected.load(Ordering::SeqCst) && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        disconnected.load(Ordering::SeqCst),
        "server did not observe the stream drop"
    );
}

#[tokio::test]
async fn lists_models_with_auth_headers() {
    let server = MockServer::start(vec![Reply::json(
        200,
        json!({"data": [
            {"type": "model", "id": "deepseek-flash"},
            {"type": "model", "id": " deepseek-v4-pro "},
            {"type": "model", "id": "deepseek-flash"},
            {"type": "model", "id": 42}
        ]}),
    )])
    .await;
    let client = provider(&server, Some("sk-list"));
    let models = client.list_models().await.expect("listing succeeds");
    assert_eq!(
        models,
        vec!["deepseek-flash".to_owned(), "deepseek-v4-pro".to_owned()]
    );
    let recorded = server.only_request();
    assert_eq!(recorded.headers.get("x-api-key").unwrap(), "sk-list");
    assert_eq!(
        recorded.headers.get("anthropic-version").unwrap(),
        "2023-06-01"
    );

    let server = MockServer::start(vec![]).await;
    let error = provider(&server, None)
        .list_models()
        .await
        .expect_err("missing key");
    assert_eq!(provider_code(&error), "MISSING_CREDENTIAL");
    assert_eq!(server.attempts(), 0);
}
