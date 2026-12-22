use serde_json::{json, Value};

#[derive(Debug, thiserror::Error)]
pub enum DshError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("permission denied: {0}")]
    Permission(String),
    #[error("cancelled: {0}")]
    Cancelled(String),
    #[error("provider error ({code}): {message}")]
    Provider { code: String, message: String },
    #[error("protocol error: {0}")]
    Protocol(String),
    #[error("storage error: {0}")]
    Storage(String),
    #[error("tool error: {0}")]
    Tool(String),
    #[error("MCP error: {0}")]
    Mcp(String),
    #[error("plugin error: {0}")]
    Plugin(String),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, DshError>;

impl DshError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Config(_) => "config/invalid",
            Self::Io(_) => "storage/io",
            Self::Json(_) => "protocol/json",
            Self::NotFound(_) => "not-found",
            Self::Permission(_) => "permission/denied",
            Self::Cancelled(_) => "gateway/cancelled",
            Self::Provider { .. } => "provider/error",
            Self::Protocol(_) => "protocol/error",
            Self::Storage(_) => "storage/error",
            Self::Tool(_) => "tool/error",
            Self::Mcp(_) => "mcp/error",
            Self::Plugin(_) => "plugin/error",
            Self::Other(_) => "gateway/internal",
        }
    }

    pub fn details(&self) -> Value {
        json!({})
    }
}
