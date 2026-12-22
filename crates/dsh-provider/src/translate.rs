//! Translation of DeepSeek Messages wire events (SSE and JSON) into core `StreamEvent`s.

use std::collections::BTreeMap;

use dsh_core::{DshError, StreamEvent, Usage};
use serde_json::{Map, Value};

use crate::deepseek::provider_error;
use crate::sse::SseEvent;

fn malformed(detail: impl AsRef<str>) -> DshError {
    provider_error(
        "MALFORMED_RESPONSE",
        format!("DeepSeek Messages stream: {}", detail.as_ref()),
    )
}

fn response_malformed(detail: impl AsRef<str>) -> DshError {
    provider_error(
        "MALFORMED_RESPONSE",
        format!("DeepSeek Messages response: {}", detail.as_ref()),
    )
}

fn object<'a>(value: Option<&'a Value>, what: &str) -> Result<&'a Map<String, Value>, DshError> {
    match value {
        Some(Value::Object(map)) => Ok(map),
        _ => Err(malformed(format!("expected {what} to be a JSON object"))),
    }
}

fn required_str<'a>(map: &'a Map<String, Value>, key: &str) -> Result<&'a str, DshError> {
    map.get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| malformed(format!("expected a string field \"{key}\"")))
}

fn refusal_error(explanation: &str) -> DshError {
    let suffix = if explanation.is_empty() {
        String::new()
    } else {
        format!(": {explanation}")
    };
    provider_error(
        "CONTENT_REFUSED",
        format!("DeepSeek refused to answer under its content safety review{suffix}"),
    )
}

fn tool_arguments_problem(arguments: &str) -> Option<String> {
    match serde_json::from_str::<Value>(arguments) {
        Ok(Value::Object(_)) => None,
        Ok(_) => Some("Tool arguments must be a JSON object".to_owned()),
        Err(error) => Some(error.to_string()),
    }
}

fn invalid_tool_arguments(name: &str, arguments: &str, problem: &str) -> DshError {
    provider_error(
        "INVALID_TOOL_ARGUMENTS",
        format!("Tool call \"{name}\": {problem}\n\nReceived arguments:\n{arguments}"),
    )
}

/// Wire token counts. Messages reports uncached input separately from cache reads and writes.
#[derive(Debug, Default, Clone, Copy)]
struct WireUsage {
    input_tokens: u64,
    output_tokens: u64,
    cache_read: u64,
    cache_write: u64,
}

impl WireUsage {
    fn update(&mut self, raw: Option<&Value>) -> Result<(), DshError> {
        let Some(raw) = raw else {
            return Ok(());
        };
        let fields = object(Some(raw), "usage")?;
        let entries: [(&str, &mut u64); 4] = [
            ("input_tokens", &mut self.input_tokens),
            ("output_tokens", &mut self.output_tokens),
            ("cache_read_input_tokens", &mut self.cache_read),
            ("cache_creation_input_tokens", &mut self.cache_write),
        ];
        for (key, slot) in entries {
            if let Some(value) = fields.get(key) {
                match value.as_u64() {
                    Some(number) => *slot = number,
                    None => return Err(malformed(format!("invalid {key}"))),
                }
            }
        }
        Ok(())
    }

    /// Core usage counts cached input inside `input_tokens`, so pricing can split it back out.
    fn to_usage(self) -> Usage {
        let input_tokens = self
            .input_tokens
            .saturating_add(self.cache_read)
            .saturating_add(self.cache_write);
        Usage {
            input_tokens,
            output_tokens: self.output_tokens,
            cache_read_input_tokens: self.cache_read,
            cache_creation_input_tokens: self.cache_write,
            reasoning_tokens: 0,
            total_tokens: input_tokens.saturating_add(self.output_tokens),
        }
    }
}

enum BlockKind {
    Text,
    Thinking,
    ToolUse {
        name: String,
        initial_input: Value,
        arguments: String,
    },
}

impl BlockKind {
    fn name(&self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Thinking => "reasoning",
            Self::ToolUse { .. } => "tool-call",
        }
    }
}

struct BlockState {
    index: usize,
    kind: BlockKind,
    closed: bool,
    json: String,
}

/// Stateful decoder for one Messages response stream. Feed parsed SSE JSON in arrival order.
#[derive(Default)]
pub(crate) struct StreamTranslator {
    blocks: BTreeMap<u64, BlockState>,
    order: Vec<u64>,
    usage: WireUsage,
    started: bool,
    stop_reason: Option<String>,
    refusal: Option<String>,
    terminal_error: Option<DshError>,
    done: bool,
}

impl StreamTranslator {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    pub(crate) fn is_done(&self) -> bool {
        self.done
    }

    /// A terminal failure to report after the events already returned from the same frame.
    pub(crate) fn take_terminal_error(&mut self) -> Option<DshError> {
        self.terminal_error.take()
    }

    /// Handle one decoded SSE JSON object. Forward-compatible unknown event types are ignored.
    pub(crate) fn handle(&mut self, event: &Value) -> Result<Vec<StreamEvent>, DshError> {
        let event = event
            .as_object()
            .ok_or_else(|| malformed("expected a JSON object"))?;
        let event_type = event
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| malformed("missing event type"))?;
        match event_type {
            "message_start" => {
                if self.started {
                    return Err(malformed("duplicate message_start"));
                }
                let message = object(event.get("message"), "message_start.message")?;
                let usage = message
                    .get("usage")
                    .filter(|value| value.is_object())
                    .ok_or_else(|| malformed("message_start without usage"))?;
                self.usage.update(Some(usage))?;
                self.started = true;
                Ok(Vec::new())
            }
            "content_block_start" => {
                if !self.started {
                    return Err(malformed("event precedes message_start"));
                }
                self.start_block(event)
            }
            "content_block_delta" => {
                if !self.started {
                    return Err(malformed("event precedes message_start"));
                }
                self.delta(event)
            }
            "content_block_stop" => {
                if !self.started {
                    return Err(malformed("event precedes message_start"));
                }
                self.stop_block(event)
            }
            "message_delta" => {
                if !self.started {
                    return Err(malformed("event precedes message_start"));
                }
                self.message_delta(event)
            }
            "message_stop" => {
                if !self.started {
                    return Err(malformed("event precedes message_start"));
                }
                self.message_stop()
            }
            _ => Ok(Vec::new()),
        }
    }

    fn start_block(&mut self, event: &Map<String, Value>) -> Result<Vec<StreamEvent>, DshError> {
        let wire_index = wire_block_index(event)?;
        if self.blocks.contains_key(&wire_index)
            || self.stop_reason.is_some()
            || self.refusal.is_some()
        {
            return Err(malformed(
                "block starts after settlement or repeats an index",
            ));
        }
        let native = object(event.get("content_block"), "content_block")?;
        let internal_index = self.order.len();
        let (kind, events) = match native.get("type").and_then(Value::as_str).unwrap_or("") {
            "text" => {
                let text = required_str(native, "text")?;
                let events = if text.is_empty() {
                    Vec::new()
                } else {
                    vec![StreamEvent::TextDelta(text.to_owned())]
                };
                (BlockKind::Text, events)
            }
            "thinking" => {
                let text = required_str(native, "thinking")?;
                if native
                    .get("signature")
                    .is_some_and(|signature| !signature.is_string())
                {
                    return Err(malformed("expected a string field \"signature\""));
                }
                let events = if text.is_empty() {
                    Vec::new()
                } else {
                    vec![StreamEvent::ReasoningDelta(text.to_owned())]
                };
                (BlockKind::Thinking, events)
            }
            "tool_use" => {
                let id = required_str(native, "id")?;
                let name = required_str(native, "name")?;
                if id.is_empty() || name.is_empty() {
                    return Err(malformed("empty tool identity"));
                }
                let initial_input = match native.get("input") {
                    Some(Value::Object(map)) => Value::Object(map.clone()),
                    _ => return Err(malformed("expected tool_use input to be a JSON object")),
                };
                let events = vec![StreamEvent::ToolCallStart {
                    index: internal_index,
                    id: id.to_owned(),
                    name: name.to_owned(),
                }];
                (
                    BlockKind::ToolUse {
                        name: name.to_owned(),
                        initial_input,
                        arguments: String::new(),
                    },
                    events,
                )
            }
            other => {
                return Err(provider_error(
                    "UNSUPPORTED_CONTENT",
                    format!("DeepSeek Messages does not support response block {other}"),
                ))
            }
        };
        self.blocks.insert(
            wire_index,
            BlockState {
                index: internal_index,
                kind,
                closed: false,
                json: String::new(),
            },
        );
        self.order.push(wire_index);
        Ok(events)
    }

    fn delta(&mut self, event: &Map<String, Value>) -> Result<Vec<StreamEvent>, DshError> {
        let wire_index = wire_block_index(event)?;
        let Some(block) = self
            .blocks
            .get_mut(&wire_index)
            .filter(|block| !block.closed)
        else {
            return Err(malformed("delta/stop without an open block"));
        };
        let delta = object(event.get("delta"), "delta")?;
        let delta_type = delta.get("type").and_then(Value::as_str).unwrap_or("");
        let compatible = matches!(
            (&block.kind, delta_type),
            (BlockKind::Text, "text_delta")
                | (BlockKind::Thinking, "thinking_delta" | "signature_delta")
                | (BlockKind::ToolUse { .. }, "input_json_delta")
        );
        if !compatible {
            return Err(malformed(format!(
                "unsupported delta {delta_type} for {}",
                block.kind.name()
            )));
        }
        let index = block.index;
        let event = match delta_type {
            "text_delta" => Some(StreamEvent::TextDelta(
                required_str(delta, "text")?.to_owned(),
            )),
            "thinking_delta" => Some(StreamEvent::ReasoningDelta(
                required_str(delta, "thinking")?.to_owned(),
            )),
            "signature_delta" => Some(StreamEvent::ReasoningSignature(
                required_str(delta, "signature")?.to_owned(),
            )),
            _ => {
                let partial = required_str(delta, "partial_json")?.to_owned();
                block.json.push_str(&partial);
                Some(StreamEvent::ToolCallArgsDelta {
                    index,
                    delta: partial,
                })
            }
        };
        Ok(event.into_iter().collect())
    }

    fn stop_block(&mut self, event: &Map<String, Value>) -> Result<Vec<StreamEvent>, DshError> {
        let wire_index = wire_block_index(event)?;
        let Some(block) = self
            .blocks
            .get_mut(&wire_index)
            .filter(|block| !block.closed)
        else {
            return Err(malformed("delta/stop without an open block"));
        };
        block.closed = true;
        let index = block.index;
        let json = std::mem::take(&mut block.json);
        let mut events = Vec::new();
        if let BlockKind::ToolUse {
            initial_input,
            arguments,
            ..
        } = &mut block.kind
        {
            if json.is_empty() {
                // Anthropic starts tool blocks with an input object and may omit JSON deltas entirely.
                let serialized =
                    serde_json::to_string(initial_input).unwrap_or_else(|_| "{}".to_owned());
                events.push(StreamEvent::ToolCallArgsDelta {
                    index,
                    delta: serialized.clone(),
                });
                *arguments = serialized;
            } else {
                *arguments = json;
            }
            events.push(StreamEvent::ToolCallEnd { index });
        }
        Ok(events)
    }

    fn message_delta(&mut self, event: &Map<String, Value>) -> Result<Vec<StreamEvent>, DshError> {
        let delta = object(event.get("delta"), "message_delta.delta")?;
        if let Some(stop) = delta.get("stop_reason").filter(|value| !value.is_null()) {
            let stop = stop
                .as_str()
                .ok_or_else(|| malformed("unsupported stop reason"))?;
            match stop {
                "refusal" => {
                    let explanation = delta
                        .get("stop_details")
                        .and_then(Value::as_object)
                        .and_then(|details| details.get("explanation"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    self.refusal = Some(explanation.to_owned());
                }
                "end_turn" | "stop_sequence" | "tool_use" | "max_tokens" => {
                    self.stop_reason = Some(stop.to_owned());
                }
                other => return Err(malformed(format!("unsupported stop reason {other}"))),
            }
        }
        if let Some(usage) = event.get("usage") {
            self.usage.update(Some(usage))?;
        }
        Ok(Vec::new())
    }

    fn message_stop(&mut self) -> Result<Vec<StreamEvent>, DshError> {
        if self.done {
            return Err(malformed(
                "message_stop without settled blocks and stop reason",
            ));
        }
        self.done = true;
        let usage = self.usage.to_usage();
        if let Some(explanation) = &self.refusal {
            // Tokens consumed before a refusal are billed, so report them before failing.
            self.terminal_error = Some(refusal_error(explanation));
            return Ok(vec![StreamEvent::Usage(usage)]);
        }
        let Some(stop_reason) = self.stop_reason.clone() else {
            return Err(malformed(
                "message_stop without settled blocks and stop reason",
            ));
        };
        let unsettled = self
            .order
            .iter()
            .any(|index| !self.blocks.get(index).is_some_and(|block| block.closed));
        if unsettled {
            return Err(malformed(
                "message_stop without settled blocks and stop reason",
            ));
        }
        if self.order.is_empty() && matches!(stop_reason.as_str(), "end_turn" | "stop_sequence") {
            return Err(provider_error(
                "EMPTY_RESPONSE",
                "DeepSeek Messages returned no content",
            ));
        }
        // Truncated tool JSON is retained on max_tokens for the caller's assembler to prune.
        if stop_reason != "max_tokens" {
            for index in &self.order {
                if let Some(BlockState {
                    kind:
                        BlockKind::ToolUse {
                            name, arguments, ..
                        },
                    ..
                }) = self.blocks.get(index)
                {
                    if let Some(problem) = tool_arguments_problem(arguments) {
                        return Err(invalid_tool_arguments(name, arguments, &problem));
                    }
                }
            }
        }
        Ok(vec![
            StreamEvent::Usage(usage),
            StreamEvent::MessageStop {
                stop_reason: Some(stop_reason),
            },
        ])
    }
}

fn wire_block_index(event: &Map<String, Value>) -> Result<u64, DshError> {
    event
        .get("index")
        .and_then(Value::as_u64)
        .filter(|index| *index <= 9_007_199_254_740_991)
        .ok_or_else(|| malformed("invalid block index"))
}

/// Parse one SSE frame's data as a Messages event object.
pub(crate) fn parse_sse_data(frame: &SseEvent) -> Result<Value, DshError> {
    let raw: Value =
        serde_json::from_str(&frame.data).map_err(|_| malformed("SSE contains invalid JSON"))?;
    let object = raw
        .as_object()
        .ok_or_else(|| malformed("expected a JSON object"))?;
    let event_type = object
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| malformed("missing event type"))?;
    if let Some(event_name) = frame.event.as_deref() {
        if event_name != event_type {
            return Err(malformed("SSE event type mismatch"));
        }
    }
    if event_type == "error" {
        return Err(crate::wire::classify_provider_error(None, Some(&raw)));
    }
    Ok(raw)
}

/// Translate a non-streamed Messages response object into the same events as a stream.
pub(crate) fn translate_message(raw: &Value) -> Result<Vec<StreamEvent>, DshError> {
    let message = raw
        .as_object()
        .ok_or_else(|| response_malformed("expected a JSON object"))?;
    if let Some(kind) = message.get("type") {
        if kind.as_str() != Some("message") {
            return Err(response_malformed("unexpected response type"));
        }
    }
    let content = message
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(|| response_malformed("content must be an array"))?;
    let mut events = Vec::new();
    let mut tool_calls: Vec<(String, String)> = Vec::new();
    for (index, block) in content.iter().enumerate() {
        let block = block
            .as_object()
            .ok_or_else(|| response_malformed("content block must be an object"))?;
        let kind = block.get("type").and_then(Value::as_str).unwrap_or("");
        match kind {
            "text" => {
                let text = block
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| response_malformed("text block is missing text"))?;
                if !text.is_empty() {
                    events.push(StreamEvent::TextDelta(text.to_owned()));
                }
            }
            "thinking" => {
                let text = block
                    .get("thinking")
                    .and_then(Value::as_str)
                    .ok_or_else(|| response_malformed("thinking block is missing thinking"))?;
                if block
                    .get("signature")
                    .is_some_and(|signature| !signature.is_string())
                {
                    return Err(response_malformed("thinking signature must be a string"));
                }
                if !text.is_empty() {
                    events.push(StreamEvent::ReasoningDelta(text.to_owned()));
                }
                if let Some(signature) = block
                    .get("signature")
                    .and_then(Value::as_str)
                    .filter(|signature| !signature.is_empty())
                {
                    events.push(StreamEvent::ReasoningSignature(signature.to_owned()));
                }
            }
            "tool_use" => {
                let id = block
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| response_malformed("tool_use block is missing id"))?;
                let name = block
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .ok_or_else(|| response_malformed("tool_use block is missing name"))?;
                let input = match block.get("input") {
                    Some(Value::Object(map)) => map,
                    _ => return Err(response_malformed("tool_use input must be a JSON object")),
                };
                let arguments = serde_json::to_string(input)?;
                events.push(StreamEvent::ToolCallStart {
                    index,
                    id: id.to_owned(),
                    name: name.to_owned(),
                });
                events.push(StreamEvent::ToolCallArgsDelta {
                    index,
                    delta: arguments.clone(),
                });
                events.push(StreamEvent::ToolCallEnd { index });
                tool_calls.push((name.to_owned(), arguments));
            }
            other => {
                return Err(provider_error(
                    "UNSUPPORTED_CONTENT",
                    format!("DeepSeek Messages does not support response block {other}"),
                ))
            }
        }
    }
    let stop_reason = message
        .get("stop_reason")
        .and_then(Value::as_str)
        .ok_or_else(|| response_malformed("missing stop_reason"))?;
    if stop_reason == "refusal" {
        let explanation = message
            .get("stop_details")
            .and_then(Value::as_object)
            .and_then(|details| details.get("explanation"))
            .and_then(Value::as_str)
            .unwrap_or("");
        return Err(refusal_error(explanation));
    }
    if !matches!(
        stop_reason,
        "end_turn" | "stop_sequence" | "tool_use" | "max_tokens"
    ) {
        return Err(response_malformed(format!(
            "unsupported stop reason {stop_reason}"
        )));
    }
    if content.is_empty() && matches!(stop_reason, "end_turn" | "stop_sequence") {
        return Err(provider_error(
            "EMPTY_RESPONSE",
            "DeepSeek Messages returned no content",
        ));
    }
    if stop_reason != "max_tokens" {
        for (name, arguments) in &tool_calls {
            if let Some(problem) = tool_arguments_problem(arguments) {
                return Err(invalid_tool_arguments(name, arguments, &problem));
            }
        }
    }
    let usage_raw = message
        .get("usage")
        .filter(|value| value.is_object())
        .ok_or_else(|| response_malformed("missing usage"))?;
    let mut usage = WireUsage::default();
    usage.update(Some(usage_raw))?;
    events.push(StreamEvent::Usage(usage.to_usage()));
    events.push(StreamEvent::MessageStop {
        stop_reason: Some(stop_reason.to_owned()),
    });
    Ok(events)
}
