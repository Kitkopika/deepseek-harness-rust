//! Messages API request serialization and provider error classification.

use std::collections::HashSet;
use std::sync::LazyLock;

use dsh_core::{ContentBlock, DshError, LlmRequest, ProviderConfig, Role};
use regex::Regex;
use serde::Serialize;
use serde_json::{json, Map, Value};

use crate::deepseek::provider_error;

#[derive(Debug, Serialize)]
struct WireMessage {
    role: &'static str,
    content: Vec<Value>,
}

/// Validate the configured root and return the API root that ends in `/v1`.
pub(crate) fn api_root(base_url: &str) -> Result<String, DshError> {
    let base = base_url.trim().trim_end_matches('/');
    let parsed = url::Url::parse(base)
        .map_err(|_| DshError::Config("provider base_url is not a valid URL".into()))?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return Err(DshError::Config(
            "provider base_url must be an http(s) URL with a host".into(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(DshError::Config(
            "provider base_url must not contain credentials".into(),
        ));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(DshError::Config(
            "provider base_url must not contain a query or fragment".into(),
        ));
    }
    if parsed.path().trim_end_matches('/').ends_with("/v1") {
        Ok(base.to_owned())
    } else {
        Ok(format!("{base}/v1"))
    }
}

pub(crate) fn messages_url(api_root: &str) -> String {
    format!("{api_root}/messages")
}

pub(crate) fn models_url(api_root: &str) -> String {
    format!("{api_root}/models")
}

/// Build the Messages request body for one `LlmRequest`.
pub(crate) fn build_request_body(
    config: &ProviderConfig,
    request: &LlmRequest,
) -> Result<Value, DshError> {
    let effort = request
        .reasoning_effort
        .as_deref()
        .unwrap_or(&config.reasoning_effort)
        .trim();
    if !matches!(effort, "off" | "low" | "high" | "max") {
        return Err(provider_error(
            "UNSUPPORTED_REASONING_EFFORT",
            format!("DeepSeek Messages does not support reasoning effort {effort}"),
        ));
    }
    let model = if request.model.trim().is_empty() {
        config.model.as_str()
    } else {
        request.model.as_str()
    };
    let max_tokens = if request.max_tokens == 0 {
        config.max_tokens
    } else {
        request.max_tokens
    };
    if max_tokens == 0 {
        return Err(provider_error(
            "INVALID_REQUEST",
            "DeepSeek Messages max_tokens must be positive",
        ));
    }

    let mut system_parts: Vec<String> = request
        .system
        .iter()
        .filter_map(|part| {
            let trimmed = part.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        })
        .collect();
    let mut messages: Vec<WireMessage> = Vec::new();
    for message in &request.messages {
        match message.role {
            Role::System => {
                let mut parts = Vec::new();
                for block in &message.content {
                    match block {
                        ContentBlock::Text { text } => {
                            let trimmed = text.trim();
                            if !trimmed.is_empty() {
                                parts.push(trimmed.to_owned());
                            }
                        }
                        _ => {
                            return Err(provider_error(
                                "INVALID_REQUEST",
                                "DeepSeek Messages does not support non-text system content",
                            ))
                        }
                    }
                }
                if !parts.is_empty() {
                    system_parts.push(parts.join("\n\n"));
                }
            }
            Role::User => {
                let content = input_blocks(&message.content);
                if !content.is_empty() {
                    push_wire(&mut messages, "user", content);
                }
            }
            Role::Assistant => {
                let content = assistant_blocks(&message.content)?;
                if !content.is_empty() {
                    push_wire(&mut messages, "assistant", content);
                }
            }
            Role::Tool => {
                let tool_use_id = message
                    .tool_call_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| {
                        provider_error(
                            "INVALID_REQUEST",
                            "DeepSeek Messages tool result is missing tool_call_id",
                        )
                    })?;
                let content = input_blocks(&message.content);
                let block = json!({
                    "type": "tool_result",
                    "tool_use_id": tool_use_id,
                    "content": content,
                });
                push_wire(&mut messages, "user", vec![block]);
            }
        }
    }
    validate_tool_pairing(&mut messages)?;

    let mut body = Map::new();
    body.insert("model".into(), json!(model));
    body.insert("stream".into(), json!(request.stream));
    body.insert("messages".into(), serde_json::to_value(&messages)?);
    body.insert("max_tokens".into(), json!(max_tokens));
    if !system_parts.is_empty() {
        body.insert("system".into(), json!(system_parts.join("\n\n")));
    }
    if effort == "off" {
        body.insert("thinking".into(), json!({ "type": "disabled" }));
    } else {
        body.insert("thinking".into(), json!({ "type": "enabled" }));
        body.insert("output_config".into(), json!({ "effort": effort }));
    }
    if let Some(temperature) = request.temperature {
        if !temperature.is_finite() {
            return Err(provider_error(
                "INVALID_REQUEST",
                "DeepSeek Messages temperature must be a finite number",
            ));
        }
        body.insert("temperature".into(), json!(temperature));
    }
    if !request.tools.is_empty() {
        let mut tools = Vec::with_capacity(request.tools.len());
        for tool in &request.tools {
            if !tool.parameters.is_object() {
                return Err(provider_error(
                    "INVALID_REQUEST",
                    format!(
                        "DeepSeek Messages tool \"{}\" parameters must be a JSON object",
                        tool.name
                    ),
                ));
            }
            tools.push(json!({
                "name": tool.name,
                "description": tool.description,
                "input_schema": tool.parameters,
            }));
        }
        body.insert("tools".into(), Value::Array(tools));
    }
    Ok(Value::Object(body))
}

fn push_wire(messages: &mut Vec<WireMessage>, role: &'static str, content: Vec<Value>) {
    if let Some(previous) = messages.last_mut() {
        if previous.role == role {
            previous.content.extend(content);
            return;
        }
    }
    messages.push(WireMessage { role, content });
}

/// User and tool-result content: text and inline images only; empty text is dropped.
fn input_blocks(blocks: &[ContentBlock]) -> Vec<Value> {
    let mut out = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text } => {
                if !text.is_empty() {
                    out.push(json!({ "type": "text", "text": text }));
                }
            }
            ContentBlock::Image {
                media_type, data, ..
            } => out.push(json!({
                "type": "image",
                "source": { "type": "base64", "media_type": media_type, "data": data },
            })),
            ContentBlock::Reasoning { .. } | ContentBlock::ToolCall { .. } => {}
        }
    }
    out
}

fn assistant_blocks(blocks: &[ContentBlock]) -> Result<Vec<Value>, DshError> {
    let mut out = Vec::new();
    for block in blocks {
        match block {
            ContentBlock::Text { text } => {
                if !text.is_empty() {
                    out.push(json!({ "type": "text", "text": text }));
                }
            }
            // Unsigned reasoning cannot be replayed to Messages; the durable text stays in history.
            ContentBlock::Reasoning { text, signature } => {
                if let Some(signature) = signature
                    .as_deref()
                    .filter(|signature| !signature.is_empty())
                {
                    out.push(
                        json!({ "type": "thinking", "thinking": text, "signature": signature }),
                    );
                }
            }
            ContentBlock::ToolCall {
                id,
                name,
                arguments,
            } => {
                // Historical arguments are not repaired into a different call; Messages needs one object.
                let input = match serde_json::from_str::<Value>(arguments) {
                    Ok(Value::Object(map)) => Value::Object(map),
                    _ => Value::Object(Map::new()),
                };
                out.push(json!({
                    "type": "tool_use",
                    "id": id,
                    "name": name,
                    "input": input,
                }));
            }
            ContentBlock::Image { .. } => {
                return Err(provider_error(
                    "INVALID_REQUEST",
                    "DeepSeek Messages cannot represent assistant image content",
                ))
            }
        }
    }
    Ok(out)
}

/// Messages requires each assistant tool call to be answered in the following user turn.
fn validate_tool_pairing(messages: &mut [WireMessage]) -> Result<(), DshError> {
    let mut pending: HashSet<String> = HashSet::new();
    for message in messages {
        if message.role == "assistant" {
            let mut calls = HashSet::new();
            for block in &message.content {
                if block.get("type").and_then(Value::as_str) == Some("tool_use") {
                    let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                    if !calls.insert(id.to_owned()) {
                        return Err(provider_error(
                            "INVALID_REQUEST",
                            "DeepSeek Messages duplicate tool call id",
                        ));
                    }
                }
            }
            pending = calls;
        } else {
            let has_results = message
                .content
                .iter()
                .any(|block| block.get("type").and_then(Value::as_str) == Some("tool_result"));
            for block in &message.content {
                if block.get("type").and_then(Value::as_str) == Some("tool_result") {
                    let id = block
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if !pending.remove(id) {
                        return Err(provider_error(
                            "INVALID_REQUEST",
                            "DeepSeek Messages tool result has no matching call",
                        ));
                    }
                }
            }
            if !pending.is_empty() {
                return Err(provider_error(
                    "INVALID_REQUEST",
                    "DeepSeek Messages tool calls need immediate results",
                ));
            }
            if has_results
                && message
                    .content
                    .iter()
                    .any(|block| block.get("type").and_then(Value::as_str) != Some("tool_result"))
            {
                let (mut results, others): (Vec<Value>, Vec<Value>) =
                    std::mem::take(&mut message.content)
                        .into_iter()
                        .partition(|block| {
                            block.get("type").and_then(Value::as_str) == Some("tool_result")
                        });
                results.extend(others);
                message.content = results;
            }
        }
    }
    if pending.is_empty() {
        Ok(())
    } else {
        Err(provider_error(
            "INVALID_REQUEST",
            "DeepSeek Messages history ends with unresolved tools",
        ))
    }
}

static STRUCTURED_CONTEXT_OVERFLOW: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[^a-z0-9])context[\s_-](?:length|window)[\s_-](?:exceed(?:ed|s)?|overflow(?:ed)?|limit[\s_-]exceeded)(?:$|[^a-z0-9])",
    )
    .expect("valid regex")
});

static OTHER_CONTEXT_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)\b(?:maximum|max)(?:\s+(?:allowed|supported))?\s+context\s+(?:length|window)\b",
        r"(?i)\b(?:request|prompt|input|messages?)\s+(?:is\s+|are\s+)?too\s+(?:large|long)\s+for\s+(?:(?:this|the)\s+)?(?:model(?:'s)?\s+)?context(?:\s+window)?\b",
        r"(?i)\b(?:input|prompt|request|messages?)\b.{0,40}\b(?:exceed(?:s|ed)?|overflows?|is\s+larger\s+than)\b.{0,40}\b(?:the\s+)?(?:model(?:'s)?\s+)?context(?:\s+(?:length|window))?\b",
        r"(?i)\b(?:input|prompt|request)\s+(?:is\s+)?too\s+(?:long|large)\s+for\s+(?:this|the)\s+model\b",
    ]
    .into_iter()
    .map(|pattern| Regex::new(pattern).expect("valid regex"))
    .collect()
});

static QUOTA_PATTERNS: LazyLock<Vec<Regex>> = LazyLock::new(|| {
    [
        r"(?i)\binsufficient[\s_-]+(?:quota|balance|credits?)\b",
        r"(?i)\b(?:quota|usage[\s_-]+limit)[\s_-]+(?:exceeded|exhausted|reached)\b",
        r"(?i)\bexceed(?:ed|s)?[\s_-]+(?:(?:your|the)[\s_-]+)?(?:current[\s_-]+)?quota\b",
        r"(?i)\b(?:balance|credits?)[\s_-]+(?:exhausted|depleted)\b",
        r"(?i)\bout[\s_-]+of[\s_-]+(?:credits?|budget)\b",
    ]
    .into_iter()
    .map(|pattern| Regex::new(pattern).expect("valid regex"))
    .collect()
});

fn is_context_window_exceeded(detail: &str) -> bool {
    STRUCTURED_CONTEXT_OVERFLOW.is_match(detail)
        || OTHER_CONTEXT_PATTERNS
            .iter()
            .any(|pattern| pattern.is_match(detail))
}

fn is_quota_exceeded(detail: &str) -> bool {
    QUOTA_PATTERNS
        .iter()
        .any(|pattern| pattern.is_match(detail))
}

/// Classify an HTTP or in-band provider error into a stable provider code.
pub(crate) fn classify_provider_error(status: Option<u16>, raw: Option<&Value>) -> DshError {
    let error = raw
        .and_then(|value| value.get("error"))
        .and_then(Value::as_object);
    let message = error
        .and_then(|error| error.get("message"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| match status {
            Some(status) => format!("DeepSeek Messages request failed ({status})"),
            None => "DeepSeek Messages request failed (stream error)".to_owned(),
        });
    let kind = error
        .and_then(|error| error.get("type"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let code_field = error
        .and_then(|error| error.get("code"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let detail = format!("{kind} {code_field} {message}");
    let code = if matches!(status, Some(401 | 403))
        || matches!(kind, "authentication_error" | "permission_error")
    {
        "AUTH".to_owned()
    } else if is_quota_exceeded(&detail) || status == Some(402) {
        "QUOTA".to_owned()
    } else if status == Some(429) || kind == "rate_limit_error" {
        "RATE_LIMIT".to_owned()
    } else if is_context_window_exceeded(&detail) {
        "CONTEXT_WINDOW_EXCEEDED".to_owned()
    } else if matches!(status, Some(400 | 413)) || kind == "invalid_request_error" {
        "INVALID_REQUEST".to_owned()
    } else if status.is_some_and(|status| status >= 500)
        || matches!(kind, "api_error" | "overloaded_error")
    {
        "SERVER".to_owned()
    } else {
        match status {
            Some(status) => format!("HTTP_{status}"),
            None => "SERVER".to_owned(),
        }
    };
    DshError::Provider { code, message }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn code(status: Option<u16>, error: Value) -> String {
        match classify_provider_error(status, Some(&json!({ "error": error }))) {
            DshError::Provider { code, .. } => code,
            other => panic!("unexpected error {other:?}"),
        }
    }

    #[test]
    fn classifies_http_and_in_band_failures_like_upstream() {
        assert_eq!(code(Some(401), json!({})), "AUTH");
        assert_eq!(code(Some(403), json!({})), "AUTH");
        assert_eq!(code(Some(402), json!({})), "QUOTA");
        assert_eq!(code(Some(429), json!({})), "RATE_LIMIT");
        assert_eq!(code(Some(400), json!({})), "INVALID_REQUEST");
        assert_eq!(code(Some(413), json!({})), "INVALID_REQUEST");
        assert_eq!(code(Some(503), json!({})), "SERVER");
        assert_eq!(code(Some(404), json!({})), "HTTP_404");
        assert_eq!(
            code(None, json!({ "type": "authentication_error" })),
            "AUTH"
        );
        assert_eq!(
            code(None, json!({ "type": "rate_limit_error" })),
            "RATE_LIMIT"
        );
        assert_eq!(
            code(None, json!({ "type": "invalid_request_error" })),
            "INVALID_REQUEST"
        );
        assert_eq!(code(None, json!({})), "SERVER");
        assert_eq!(
            code(
                Some(400),
                json!({ "message": "maximum context length exceeded" })
            ),
            "CONTEXT_WINDOW_EXCEEDED"
        );
        assert_eq!(
            code(Some(400), json!({ "message": "insufficient balance" })),
            "QUOTA"
        );
        assert_eq!(
            code(
                Some(400),
                json!({ "message": "prompt is too long for this model" })
            ),
            "CONTEXT_WINDOW_EXCEEDED"
        );
        assert_eq!(
            code(
                Some(400),
                json!({ "message": "you exceeded your current quota" })
            ),
            "QUOTA"
        );
    }

    #[test]
    fn fallback_message_names_status_only() {
        let error = classify_provider_error(Some(418), None);
        match error {
            DshError::Provider { code, message } => {
                assert_eq!(code, "HTTP_418");
                assert_eq!(message, "DeepSeek Messages request failed (418)");
            }
            other => panic!("unexpected error {other:?}"),
        }
    }

    #[test]
    fn api_root_reuses_terminal_v1_and_rejects_unsafe_urls() {
        assert_eq!(
            api_root("https://api.deepseek.com/anthropic").unwrap(),
            "https://api.deepseek.com/anthropic/v1"
        );
        assert_eq!(
            api_root("https://api.deepseek.com/anthropic/").unwrap(),
            "https://api.deepseek.com/anthropic/v1"
        );
        assert_eq!(
            api_root("https://api.deepseek.com/v1").unwrap(),
            "https://api.deepseek.com/v1"
        );
        assert_eq!(
            api_root("http://127.0.0.1:8080").unwrap(),
            "http://127.0.0.1:8080/v1"
        );
        assert!(api_root("https://user:secret@example.com").is_err());
        assert!(api_root("https://example.com?key=secret").is_err());
        assert!(api_root("ftp://example.com").is_err());
    }
}
