use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub type SessionId = String;
pub type MessageId = String;

#[derive(Debug, Clone, Default)]
pub struct PromptInput {
    pub text: String,
    pub images: Vec<PromptImage>,
}

#[derive(Debug, Clone)]
pub struct PromptImage {
    pub media_type: String,
    pub data: String,
    pub name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Reasoning {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    ToolCall {
        id: String,
        name: String,
        arguments: String,
    },
    Image {
        media_type: String,
        data: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        Self::Text { text: text.into() }
    }
    pub fn as_text(&self) -> Option<&str> {
        match self {
            Self::Text { text } => Some(text),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatMessage {
    pub role: Role,
    pub content: Vec<ContentBlock>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

impl ChatMessage {
    pub fn system(text: impl Into<String>) -> Self {
        Self {
            role: Role::System,
            content: vec![ContentBlock::text(text)],
            tool_call_id: None,
            tool_name: None,
        }
    }
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            content: vec![ContentBlock::text(text)],
            tool_call_id: None,
            tool_name: None,
        }
    }
    pub fn assistant(content: Vec<ContentBlock>) -> Self {
        Self {
            role: Role::Assistant,
            content,
            tool_call_id: None,
            tool_name: None,
        }
    }
    pub fn tool_result(
        call_id: impl Into<String>,
        name: impl Into<String>,
        text: impl Into<String>,
    ) -> Self {
        Self {
            role: Role::Tool,
            content: vec![ContentBlock::text(text)],
            tool_call_id: Some(call_id.into()),
            tool_name: Some(name.into()),
        }
    }
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter_map(|b| match b {
                ContentBlock::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    #[serde(default = "empty_object_schema")]
    pub parameters: Value,
}

fn empty_object_schema() -> Value {
    json!({"type": "object", "properties": {}})
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolResult {
    pub call_id: String,
    pub name: String,
    pub content: String,
    #[serde(default)]
    pub is_error: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default, alias = "cache_read_input_tokens")]
    pub cache_read_input_tokens: u64,
    #[serde(default, alias = "cache_creation_input_tokens")]
    pub cache_creation_input_tokens: u64,
    #[serde(default)]
    pub reasoning_tokens: u64,
    #[serde(default)]
    pub total_tokens: u64,
}

impl Usage {
    /// Provider-reported input tokens include cache hits and misses.
    pub fn cache_hit_rate(&self) -> Option<f64> {
        let total = self
            .input_tokens
            .max(self.cache_read_input_tokens + self.cache_creation_input_tokens);
        if total == 0 {
            return None;
        }
        Some(self.cache_read_input_tokens as f64 / total as f64 * 100.0)
    }

    pub fn merge(&mut self, other: &Usage) {
        self.input_tokens = self.input_tokens.max(other.input_tokens);
        self.output_tokens = self.output_tokens.max(other.output_tokens);
        self.cache_read_input_tokens = self
            .cache_read_input_tokens
            .max(other.cache_read_input_tokens);
        self.cache_creation_input_tokens = self
            .cache_creation_input_tokens
            .max(other.cache_creation_input_tokens);
        self.reasoning_tokens = self.reasoning_tokens.max(other.reasoning_tokens);
        self.total_tokens = self.input_tokens + self.output_tokens;
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Pricing {
    pub input_per_million: f64,
    pub cache_read_per_million: f64,
    pub cache_write_per_million: f64,
    pub output_per_million: f64,
}

impl Default for Pricing {
    fn default() -> Self {
        Self {
            input_per_million: 0.0,
            cache_read_per_million: 0.0,
            cache_write_per_million: 0.0,
            output_per_million: 0.0,
        }
    }
}

impl Pricing {
    pub fn cost_usd(&self, usage: &Usage) -> f64 {
        let cache_read = usage.cache_read_input_tokens.min(usage.input_tokens);
        let cache_write = usage
            .cache_creation_input_tokens
            .min(usage.input_tokens.saturating_sub(cache_read));
        let fresh = usage.input_tokens.saturating_sub(cache_read + cache_write);
        (fresh as f64 * self.input_per_million
            + cache_read as f64 * self.cache_read_per_million
            + cache_write as f64 * self.cache_write_per_million
            + usage.output_tokens as f64 * self.output_per_million)
            / 1_000_000.0
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ModelSelection {
    pub provider: String,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
}

impl Default for ModelSelection {
    fn default() -> Self {
        Self {
            provider: "deepseek-official".into(),
            model: "deepseek-flash".into(),
            reasoning_effort: Some("high".into()),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct ModelInfo {
    pub provider: String,
    pub id: String,
    pub name: String,
    pub context_window: u64,
    pub max_tokens: u64,
    pub reasoning_efforts: Vec<String>,
    pub input: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct LlmRequest {
    pub model: String,
    pub system: Vec<String>,
    pub messages: Vec<ChatMessage>,
    pub tools: Vec<ToolDefinition>,
    pub max_tokens: u32,
    pub reasoning_effort: Option<String>,
    pub temperature: Option<f64>,
    pub stream: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    ReasoningDelta(String),
    ReasoningSignature(String),
    ToolCallStart {
        index: usize,
        id: String,
        name: String,
    },
    ToolCallArgsDelta {
        index: usize,
        delta: String,
    },
    ToolCallEnd {
        index: usize,
    },
    Usage(Usage),
    MessageStop {
        stop_reason: Option<String>,
    },
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSummary {
    #[serde(rename = "sessionId")]
    pub session_id: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: i64,
    #[serde(default)]
    pub running: bool,
    #[serde(default)]
    pub blank: bool,
    #[serde(default, rename = "agentAvailable")]
    pub agent_available: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projections: Option<Value>,
}

pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

pub fn estimate_tokens(text: &str) -> u64 {
    // Cheap deterministic estimator: ~4 ASCII chars per token, CJK closer to one token per char.
    let mut ascii = 0u64;
    let mut wide = 0u64;
    for ch in text.chars() {
        if ch.is_ascii() {
            ascii += 1;
        } else {
            wide += 1;
        }
    }
    ascii.div_ceil(4) + wide
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_rate_uses_provider_counts_and_handles_zero() {
        assert_eq!(Usage::default().cache_hit_rate(), None);
        let u = Usage {
            input_tokens: 100,
            cache_read_input_tokens: 80,
            cache_creation_input_tokens: 10,
            ..Default::default()
        };
        assert!((u.cache_hit_rate().unwrap() - 80.0).abs() < 1e-9);
    }

    #[test]
    fn cost_separates_cache_read_and_write() {
        let p = Pricing {
            input_per_million: 2.0,
            cache_read_per_million: 0.2,
            cache_write_per_million: 2.5,
            output_per_million: 8.0,
        };
        let u = Usage {
            input_tokens: 1_000_000,
            cache_read_input_tokens: 600_000,
            cache_creation_input_tokens: 100_000,
            output_tokens: 100_000,
            ..Default::default()
        };
        let expected = 300_000.0 * 2.0 / 1e6
            + 600_000.0 * 0.2 / 1e6
            + 100_000.0 * 2.5 / 1e6
            + 100_000.0 * 8.0 / 1e6;
        assert!((p.cost_usd(&u) - expected).abs() < 1e-12);
    }
}
