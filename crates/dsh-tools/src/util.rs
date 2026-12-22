use dsh_core::{DshError, Result};
use serde_json::Value;

pub(crate) fn tool_err(message: impl Into<String>) -> DshError {
    DshError::Tool(message.into())
}

pub(crate) fn arg_str(args: &Value, key: &str) -> Result<String> {
    match args.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(tool_err(format!("`{key}` must be a string"))),
        None => Err(tool_err(format!("missing required argument `{key}`"))),
    }
}

pub(crate) fn optional_str(args: &Value, key: &str) -> Result<Option<String>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(tool_err(format!("`{key}` must be a string"))),
    }
}

pub(crate) fn optional_bool(args: &Value, key: &str) -> Result<Option<bool>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(tool_err(format!("`{key}` must be a boolean"))),
    }
}

pub(crate) fn optional_u64(args: &Value, key: &str) -> Result<Option<u64>> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .map(Some)
            .ok_or_else(|| tool_err(format!("`{key}` must be a positive integer"))),
        Some(_) => Err(tool_err(format!("`{key}` must be a positive integer"))),
    }
}

pub(crate) fn required_non_blank(args: &Value, key: &str) -> Result<String> {
    let value = arg_str(args, key)?;
    if value.trim().is_empty() {
        return Err(tool_err(format!("`{key}` must be a non-empty string")));
    }
    Ok(value)
}

pub(crate) fn head_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) fn tail_bytes(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut start = text.len() - max_bytes;
    while start < text.len() && !text.is_char_boundary(start) {
        start += 1;
    }
    &text[start..]
}

pub(crate) fn truncate_chars(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max_chars).collect();
    out.push_str(&format!("... (line truncated to {max_chars} chars)"));
    out
}

pub(crate) fn invalid_args(message: impl Into<String>) -> DshError {
    tool_err(format!("invalid arguments: {}", message.into()))
}
