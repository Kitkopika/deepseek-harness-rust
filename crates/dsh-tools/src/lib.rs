//! Native Rust tools and the guarded tool registry.

mod file_tools;
mod patch;
mod search;
mod shell;
mod todo;
mod util;
mod web;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use dsh_core::{DshError, Result, ToolDefinition, ToolPolicy};
use serde_json::Value;
use tokio_util::sync::CancellationToken;

pub use file_tools::{EditTool, ListDirTool, ReadTool, WriteTool};
pub use patch::ApplyPatchTool;
pub use search::{GlobTool, GrepTool};
pub use shell::{BashTool, PwshTool};
pub use todo::TodoWriteTool;
pub use web::{WebFetchTool, WebSearchTool};

/// Per-call execution context shared by every built-in tool.
#[derive(Debug, Clone)]
pub struct ToolContext {
    pub cwd: PathBuf,
    pub policy: ToolPolicy,
    pub cancel: CancellationToken,
    pub session_id: Option<String>,
    pub workspace_roots: Vec<PathBuf>,
}

impl ToolContext {
    /// Create a context whose only allowed workspace root is `cwd`.
    pub fn new(cwd: impl Into<PathBuf>, policy: ToolPolicy) -> Self {
        let cwd = cwd.into();
        Self {
            workspace_roots: vec![cwd.clone()],
            cwd,
            policy,
            cancel: CancellationToken::new(),
            session_id: None,
        }
    }

    /// Replace the workspace roots. An empty list falls back to `cwd`.
    pub fn with_workspace_roots<I, P>(mut self, roots: I) -> Self
    where
        I: IntoIterator<Item = P>,
        P: Into<PathBuf>,
    {
        self.workspace_roots = roots.into_iter().map(Into::into).collect();
        self
    }

    pub fn with_cancel(mut self, cancel: CancellationToken) -> Self {
        self.cancel = cancel;
        self
    }

    pub fn with_session_id(mut self, session_id: impl Into<String>) -> Self {
        self.session_id = Some(session_id.into());
        self
    }

    /// Return `DshError::Cancelled` when the call's token has been cancelled.
    pub fn check_cancelled(&self) -> Result<()> {
        if self.cancel.is_cancelled() {
            Err(DshError::Cancelled("tool call cancelled".into()))
        } else {
            Ok(())
        }
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn definition(&self) -> ToolDefinition;
    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String>;
}

/// Name-indexed tool registry. `definitions()` follows registration order.
#[derive(Default)]
pub struct ToolRegistry {
    tools: Vec<(String, Arc<dyn Tool>)>,
    index: HashMap<String, usize>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register a tool; a later registration with the same name replaces the
    /// earlier one in place, keeping definition order deterministic.
    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.definition().name;
        if let Some(&position) = self.index.get(&name) {
            self.tools[position].1 = tool;
        } else {
            self.index.insert(name.clone(), self.tools.len());
            self.tools.push((name, tool));
        }
    }

    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools
            .iter()
            .map(|(_, tool)| tool.definition())
            .collect()
    }

    pub fn has(&self, name: &str) -> bool {
        self.index.contains_key(name)
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.index
            .get(name)
            .and_then(|&position| self.tools.get(position))
            .map(|(_, tool)| tool.clone())
    }

    pub async fn execute(&self, name: &str, args: Value, ctx: &ToolContext) -> Result<String> {
        let tool = self
            .get(name)
            .ok_or_else(|| DshError::NotFound(format!("unknown tool: {name}")))?;
        ctx.check_cancelled()?;
        tool.execute(args, ctx).await
    }

    /// Registry containing every built-in tool in a fixed order.
    pub fn builtin() -> Self {
        let mut registry = Self::new();
        registry.register(Arc::new(ReadTool));
        registry.register(Arc::new(WriteTool));
        registry.register(Arc::new(EditTool));
        registry.register(Arc::new(ApplyPatchTool));
        registry.register(Arc::new(GlobTool));
        registry.register(Arc::new(GrepTool));
        registry.register(Arc::new(ListDirTool));
        registry.register(Arc::new(PwshTool));
        registry.register(Arc::new(BashTool));
        registry.register(Arc::new(WebFetchTool));
        registry.register(Arc::new(WebSearchTool));
        registry.register(Arc::new(TodoWriteTool));
        registry
    }
}
