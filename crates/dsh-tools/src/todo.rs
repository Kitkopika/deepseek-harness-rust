use async_trait::async_trait;
use dsh_core::{Result, ToolDefinition};
use serde_json::{json, Value};

use crate::file_tools::ensure_not_cancelled;
use crate::util::tool_err;
use crate::{Tool, ToolContext};

pub struct TodoWriteTool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

impl TodoStatus {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "pending" => Some(Self::Pending),
            "in_progress" => Some(Self::InProgress),
            "completed" => Some(Self::Completed),
            _ => None,
        }
    }
}

#[async_trait]
impl Tool for TodoWriteTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "todo_write".into(),
            description: "Record and update a task list to plan multi-step work and show progress; skip it for trivial single-step tasks. Pass the COMPLETE task list on every call; it replaces any previous list. Mark each todo `completed` as soon as it is done.".into(),
            parameters: json!({
                "type": "object",
                "properties": {
                    "todos": {
                        "type": "array",
                        "description": "The COMPLETE task list, replacing any previous list.",
                        "items": {
                            "type": "object",
                            "properties": {
                                "content": { "type": "string", "description": "What the task is — a short imperative line." },
                                "status": { "type": "string", "enum": ["pending", "in_progress", "completed"], "description": "pending (not started) | in_progress (now) | completed (done)." }
                            },
                            "required": ["content", "status"],
                            "additionalProperties": false
                        }
                    }
                },
                "required": ["todos"],
                "additionalProperties": false
            }),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        ensure_not_cancelled(ctx)?;
        let Some(items) = args.get("todos").and_then(Value::as_array) else {
            return Err(tool_err("`todos` must be an array"));
        };
        let mut seen: Vec<String> = Vec::new();
        let mut pending = 0usize;
        let mut in_progress = 0usize;
        let mut completed = 0usize;
        for (index, item) in items.iter().enumerate() {
            let Some(object) = item.as_object() else {
                return Err(tool_err(format!("todos[{index}] must be an object")));
            };
            for key in object.keys() {
                if key != "content" && key != "status" {
                    return Err(tool_err(format!(
                        "todos[{index}] has unexpected property `{key}`"
                    )));
                }
            }
            let Some(content) = object.get("content").and_then(Value::as_str) else {
                return Err(tool_err(format!(
                    "todos[{index}].content must be a non-empty string"
                )));
            };
            let content = content.trim();
            if content.is_empty() {
                return Err(tool_err(format!(
                    "todos[{index}].content must be a non-empty string"
                )));
            }
            if seen.iter().any(|existing| existing == content) {
                return Err(tool_err(format!(
                    "todos[{index}].content duplicates \"{content}\""
                )));
            }
            seen.push(content.to_string());
            let Some(status) = object.get("status").and_then(Value::as_str) else {
                return Err(tool_err(format!(
                    "todos[{index}].status must be one of pending, in_progress, completed"
                )));
            };
            match TodoStatus::parse(status) {
                Some(TodoStatus::Pending) => pending += 1,
                Some(TodoStatus::InProgress) => in_progress += 1,
                Some(TodoStatus::Completed) => completed += 1,
                None => {
                    return Err(tool_err(format!(
                        "todos[{index}].status `{status}` must be one of pending, in_progress, completed"
                    )));
                }
            }
        }
        Ok(format!(
            "Updated todo list: {pending} pending, {in_progress} in progress, {completed} completed."
        ))
    }
}
