//! Agent lifecycle, context construction, streaming and tool orchestration.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use dsh_core::{
    estimate_tokens, now_ms, AppConfig, BusEvent, ChatMessage, ContentBlock, DshError, DshPaths,
    EventBus, LlmRequest, PromptInput, Result, Role, StreamEvent, ToolCall, ToolDefinition, Usage,
};
use dsh_extensions::{compose_instructions, SkillCatalog};
use dsh_mcp::{McpClient, McpServerConfig};
use dsh_provider::{DeepSeekProvider, LanguageModel};
use dsh_storage::session::{EventOptions, SessionLog};
use dsh_storage::{CredentialsStore, SessionStore, SettingsStore};
use dsh_tools::{ToolContext, ToolRegistry};
use futures_util::StreamExt;
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

pub struct AgentEngine {
    pub paths: DshPaths,
    pub config: AppConfig,
    pub store: SessionStore,
    pub bus: EventBus,
    model: Arc<dyn LanguageModel>,
    tools: Arc<RwLock<ToolRegistry>>,
    cancellations: Arc<Mutex<HashMap<String, CancellationToken>>>,
    stream_revisions: Arc<Mutex<HashMap<String, u64>>>,
    mcp_clients: Arc<Mutex<Vec<Arc<McpClient>>>>,
}

impl AgentEngine {
    pub fn new(paths: DshPaths, profile: &str, store: SessionStore, bus: EventBus) -> Result<Self> {
        let credentials = CredentialsStore::new(paths.credentials_file());
        let settings = SettingsStore::new(paths.clone(), credentials);
        let config = settings.app_config(profile);
        let provider = DeepSeekProvider::new(config.provider.clone())?;
        Ok(Self::with_parts(
            paths,
            config,
            Arc::new(provider),
            Arc::new(RwLock::new(ToolRegistry::builtin())),
            store,
            bus,
        ))
    }

    pub fn with_parts(
        paths: DshPaths,
        config: AppConfig,
        model: Arc<dyn LanguageModel>,
        tools: Arc<RwLock<ToolRegistry>>,
        store: SessionStore,
        bus: EventBus,
    ) -> Self {
        Self {
            paths,
            config,
            store,
            bus,
            model,
            tools,
            cancellations: Arc::new(Mutex::new(HashMap::new())),
            stream_revisions: Arc::new(Mutex::new(HashMap::new())),
            mcp_clients: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn register_tool(&self, tool: Arc<dyn dsh_tools::Tool>) {
        self.tools.write().register(tool);
    }

    pub fn tool_definitions(&self) -> Vec<ToolDefinition> {
        self.tools.read().definitions()
    }

    /// Connect one MCP server and register each discovered tool as `mcp__<server>__<tool>`.
    pub async fn register_mcp_server(&self, config: McpServerConfig) -> Result<Vec<String>> {
        let server_name = config.name.clone();
        let client = Arc::new(McpClient::connect(config).await?);
        let definitions = client.list_tool_definitions().await?;
        let mut registered = Vec::new();
        for definition in definitions {
            let local_name = format!(
                "mcp__{}__{}",
                sanitize_tool_segment(&server_name),
                sanitize_tool_segment(&definition.name)
            );
            let tool = McpProxyTool {
                local_name: local_name.clone(),
                remote_name: definition.name.clone(),
                description: definition.description.clone(),
                parameters: definition.parameters.clone(),
                client: client.clone(),
            };
            self.tools.write().register(Arc::new(tool));
            registered.push(local_name);
        }
        self.mcp_clients.lock().push(client);
        Ok(registered)
    }

    pub async fn shutdown_mcp(&self) {
        let clients: Vec<Arc<McpClient>> = self.mcp_clients.lock().drain(..).collect();
        for client in clients {
            let _ = client.shutdown().await;
        }
    }

    /// Connect every MCP server configured in `mcp.json` or the active profile's Cordis rows.
    pub async fn register_configured_mcp(&self) -> Vec<String> {
        let credentials = CredentialsStore::new(self.paths.credentials_file());
        let configs = match dsh_mcp::load_server_configs(self.paths.home(), &self.config.profile) {
            Ok(configs) => configs,
            Err(err) => {
                tracing::warn!(error = %err, "could not load MCP server configuration");
                return Vec::new();
            }
        };
        let mut all = Vec::new();
        for mut config in configs {
            expand_mcp_credentials(&mut config, &credentials);
            let name = config.name.clone();
            match self.register_mcp_server(config).await {
                Ok(names) => {
                    tracing::info!(server = %name, tools = names.len(), "MCP server connected");
                    all.extend(names);
                }
                Err(err) => {
                    tracing::warn!(server = %name, error = %err, "MCP server failed to connect")
                }
            }
        }
        all
    }

    pub fn cancel(&self, session_id: &str) {
        if let Some(token) = self.cancellations.lock().get(session_id) {
            token.cancel();
        }
    }

    fn append_live(
        &self,
        session_id: &str,
        event_type: &str,
        data: Value,
        opts: EventOptions,
    ) -> Result<Value> {
        let event = self.store.append(session_id, event_type, data, opts)?;
        self.bus.send(BusEvent::Session {
            session_id: session_id.to_owned(),
            event: json!({"event": event}),
        });
        Ok(event)
    }

    fn send_assistant_frame(&self, session_id: &str, frame: Value) {
        self.bus.send(BusEvent::Session {
            session_id: session_id.to_owned(),
            event: json!({"assistant": frame}),
        });
    }

    fn next_revision(&self, session_id: &str) -> u64 {
        let mut revisions = self.stream_revisions.lock();
        let value = revisions.entry(session_id.to_owned()).or_insert(0);
        *value += 1;
        *value
    }

    pub async fn run_turn(&self, session_id: &str, prompt: PromptInput) -> Result<String> {
        let log = self.store.load(session_id)?;
        let cwd = PathBuf::from(&log.header.cwd);
        let turn = log
            .events
            .iter()
            .filter(|e| e.get("type").and_then(Value::as_str) == Some("turn/start"))
            .filter_map(|e| e.pointer("/data/turn").and_then(Value::as_u64))
            .max()
            .unwrap_or(0)
            + 1;
        let cancel = CancellationToken::new();
        {
            let mut map = self.cancellations.lock();
            if map.contains_key(session_id) {
                return Err(DshError::Other(
                    "session/agent-busy: session already running".into(),
                ));
            }
            map.insert(session_id.to_owned(), cancel.clone());
        }
        let result = self
            .run_turn_inner(session_id, prompt, cwd, turn, cancel)
            .await;
        self.cancellations.lock().remove(session_id);
        result
    }

    async fn run_turn_inner(
        &self,
        session_id: &str,
        prompt: PromptInput,
        cwd: PathBuf,
        turn: u64,
        cancel: CancellationToken,
    ) -> Result<String> {
        self.append_live(
            session_id,
            "turn/start",
            json!({"turn": turn}),
            EventOptions::default(),
        )?;
        let mut content = Vec::new();
        if !prompt.text.is_empty() {
            content.push(json!({"type": "text", "text": prompt.text}));
        }
        for image in &prompt.images {
            let mut block =
                json!({"type": "image", "mediaType": image.media_type, "data": image.data});
            if let Some(name) = &image.name {
                block["name"] = json!(name);
            }
            content.push(block);
        }
        let user_event = self.append_live(
            session_id,
            "user/message",
            json!({
                "content": content,
                "source": {"kind": "user", "rpcId": uuid::Uuid::new_v4().to_string()},
                "role": "user",
                "id": uuid::Uuid::new_v4().to_string()
            }),
            EventOptions {
                surface_op: Some("append".into()),
                ..Default::default()
            },
        )?;
        let user_seq = user_event.get("seq").and_then(Value::as_i64).unwrap_or(0);
        let existing_title = self.store.load(session_id)?.title();
        if existing_title.is_none() {
            let first_line = prompt
                .text
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .unwrap_or("New session");
            let mut title: String = first_line.chars().take(48).collect();
            if first_line.chars().count() > 48 {
                title.push('…');
            }
            let _ = self.append_live(
                session_id,
                "session/title",
                json!({"title": title, "messageSeqs": [user_seq], "source": {"kind": "fallback"}}),
                EventOptions::default(),
            );
        }

        let mut last_text = String::new();
        let mut step = 0u64;
        let mut final_reason = json!({"kind": "completed"});
        let outcome: Result<()> = async {
            loop {
                if cancel.is_cancelled() {
                    final_reason = json!({"kind": "aborted", "reason": "cancelled by user"});
                    return Err(DshError::Cancelled("cancelled by user".into()));
                }
                step += 1;
                if step > self.config.max_steps_per_turn as u64 {
                    final_reason = json!({"kind": "error", "error": {"message": "maximum steps per turn exceeded", "code": "MAX_STEPS"}});
                    return Err(DshError::Other("maximum steps per turn exceeded".into()));
                }
                self.append_live(
                    session_id,
                    "step/start",
                    json!({"turn": turn, "step": step}),
                    EventOptions::default(),
                )?;
                let log = self.store.load(session_id)?;
                let system = self.system_sections(&cwd)?;
                let messages = build_history(&log, self.config.max_context_tokens, self.config.compaction_threshold);
                let tools = self.tool_definitions();
                let selection = current_model(&log, &self.config);
                let request = LlmRequest {
                    model: selection.1,
                    system,
                    messages,
                    tools,
                    max_tokens: self.config.provider.max_tokens,
                    reasoning_effort: selection.2,
                    temperature: None,
                    stream: true,
                };
                let attempt = self
                    .run_model_step(session_id, &cwd, turn, step, request, &cancel)
                    .await?;
                if !attempt.text.is_empty() {
                    last_text = attempt.text.clone();
                }
                if !attempt.tool_calls.is_empty() {
                    let tool_calls: Vec<ToolCall> = attempt
                        .tool_calls
                        .values()
                        .map(|acc| ToolCall {
                            id: acc.id.clone(),
                            name: acc.name.clone(),
                            arguments: serde_json::from_str(&acc.arguments).unwrap_or_else(|_| json!({})),
                        })
                        .collect();
                    let mut call_seqs = Vec::new();
                    for call in &tool_calls {
                        let raw_args = attempt
                            .tool_calls
                            .values()
                            .find(|a| a.id == call.id)
                            .map(|a| a.arguments.clone())
                            .unwrap_or_else(|| call.arguments.to_string());
                        let event = self.append_live(
                            session_id,
                            "tool/call",
                            json!({
                                "turn": turn,
                                "step": step,
                                "callId": call.id,
                                "name": call.name,
                                "arguments": raw_args,
                            }),
                            EventOptions::default(),
                        )?;
                        call_seqs.push(event.get("seq").and_then(Value::as_i64).unwrap_or(0));
                    }
                    let tool_ctx = ToolContext::new(&cwd, self.config.tools.clone())
                        .with_cancel(cancel.clone())
                        .with_session_id(session_id);
                    for (index, call) in tool_calls.iter().enumerate() {
                        if cancel.is_cancelled() {
                            final_reason = json!({"kind": "aborted", "reason": "cancelled by user"});
                            return Err(DshError::Cancelled("cancelled by user".into()));
                        }
                        let tool = self.tools.read().get(&call.name);
                        let result = match tool {
                            Some(tool) => tool.execute(call.arguments.clone(), &tool_ctx).await,
                            None => Err(DshError::NotFound(format!("unknown tool: {}", call.name))),
                        };
                        let (text, is_error) = match result {
                            Ok(text) => (text, false),
                            Err(DshError::Cancelled(_)) => {
                                final_reason = json!({"kind": "aborted", "reason": "cancelled by user"});
                                return Err(DshError::Cancelled("cancelled by user".into()));
                            }
                            Err(err) => (err.to_string(), true),
                        };
                        let _ = self.append_live(
                            session_id,
                            "tool/result",
                            json!({
                                "turn": turn,
                                "step": step,
                                "message": {
                                    "role": "tool",
                                    "source": {"kind": "tool", "callId": call.id},
                                    "toolCallId": call.id,
                                    "content": [{"type": "text", "text": text}],
                                    "isError": is_error,
                                    "id": uuid::Uuid::new_v4().to_string()
                                }
                            }),
                            EventOptions {
                                surface_op: Some("append".into()),
                                source_event_seqs: Some(vec![call_seqs.get(index).copied().unwrap_or(0)]),
                                ..Default::default()
                            },
                        )?;
                    }
                    self.append_live(
                        session_id,
                        "step/end",
                        json!({"turn": turn, "step": step}),
                        EventOptions::default(),
                    )?;
                    continue;
                }
                self.append_live(
                    session_id,
                    "step/end",
                    json!({"turn": turn, "step": step}),
                    EventOptions::default(),
                )?;
                if attempt.stop_reason.as_deref() == Some("max_tokens") {
                    final_reason = json!({"kind": "max-tokens"});
                }
                break Ok(());
            }
        }
        .await;

        let reason = if let Err(err) = &outcome {
            if matches!(err, DshError::Cancelled(_)) {
                json!({"kind": "aborted", "reason": "cancelled by user"})
            } else {
                json!({"kind": "error", "error": {"message": err.to_string(), "code": error_code(err)}})
            }
        } else {
            final_reason
        };
        let _ = self.append_live(
            session_id,
            "turn/end",
            json!({"turn": turn, "reason": reason}),
            EventOptions::default(),
        );
        self.bus.emit(
            "api-session/activity",
            vec![json!(session_id), json!(now_ms())],
        );
        outcome.map(|_| last_text)
    }

    fn system_sections(&self, cwd: &std::path::Path) -> Result<Vec<String>> {
        let mut sections = vec![self.config.system_prompt.trim().to_owned()];
        if let Ok(instructions) = compose_instructions(cwd, self.paths.home()) {
            if !instructions.trim().is_empty() {
                sections.push(instructions);
            }
        }
        if let Ok(catalog) = SkillCatalog::discover(self.paths.home(), cwd) {
            let entries = catalog.list();
            if !entries.is_empty() {
                let mut text = String::from("## Available skills\n\n");
                for skill in entries {
                    text.push_str(&format!("- `{}`: {}\n", skill.name, skill.description));
                }
                sections.push(text);
            }
        }
        sections.retain(|s| !s.trim().is_empty());
        Ok(sections)
    }

    async fn run_model_step(
        &self,
        session_id: &str,
        _cwd: &std::path::Path,
        turn: u64,
        step: u64,
        request: LlmRequest,
        cancel: &CancellationToken,
    ) -> Result<ModelStep> {
        let started_after = self.store.load(session_id)?.last_seq().unwrap_or(-1);
        let attempt_id = format!("attempt-{}", uuid::Uuid::new_v4());
        let revision = self.next_revision(session_id);
        let mut live_index = 0u64;
        self.send_assistant_frame(
            session_id,
            json!({
                "type": "start",
                "attemptId": attempt_id,
                "revision": revision,
                "startedAfterSeq": started_after,
                "turn": turn,
                "step": step,
            }),
        );
        let mut stream = self.model.stream(request).await?;
        let mut reasoning = String::new();
        let mut signature: Option<String> = None;
        let mut text = String::new();
        let mut tool_calls: BTreeMap<usize, ToolAcc> = BTreeMap::new();
        let mut usage = Usage::default();
        let mut stop_reason = None;
        let mut live_reasoning_index: Option<usize> = None;
        let mut live_text_index: Option<usize> = None;
        let mut live_tool_indexes: HashMap<usize, usize> = HashMap::new();
        let mut next_block_index = 0usize;

        loop {
            let next = tokio::select! {
                _ = cancel.cancelled() => {
                    self.send_assistant_frame(session_id, json!({
                        "type": "end", "attemptId": attempt_id, "revision": revision,
                        "index": live_index, "outcome": {"kind": "abandoned"}
                    }));
                    return Err(DshError::Cancelled("cancelled by user".into()));
                }
                item = stream.next() => item,
            };
            let Some(item) = next else { break };
            let event = item?;
            let mut send_chunk = |chunk: Value| {
                self.send_assistant_frame(
                    session_id,
                    json!({
                        "type": "chunk",
                        "attemptId": attempt_id,
                        "revision": revision,
                        "index": live_index,
                        "time": now_ms(),
                        "chunk": chunk,
                    }),
                );
                live_index += 1;
            };
            match event {
                StreamEvent::ReasoningDelta(delta) => {
                    let idx = *live_reasoning_index.get_or_insert_with(|| {
                        let idx = next_block_index;
                        next_block_index += 1;
                        send_chunk(
                            json!({"type": "block-start", "index": idx, "blockType": "reasoning"}),
                        );
                        idx
                    });
                    reasoning.push_str(&delta);
                    send_chunk(json!({"type": "reasoning-delta", "index": idx, "text": delta}));
                }
                StreamEvent::ReasoningSignature(value) => {
                    signature = Some(value);
                }
                StreamEvent::TextDelta(delta) => {
                    let idx = *live_text_index.get_or_insert_with(|| {
                        let idx = next_block_index;
                        next_block_index += 1;
                        send_chunk(
                            json!({"type": "block-start", "index": idx, "blockType": "text"}),
                        );
                        idx
                    });
                    text.push_str(&delta);
                    send_chunk(json!({"type": "text-delta", "index": idx, "text": delta}));
                }
                StreamEvent::ToolCallStart { index, id, name } => {
                    let block_idx = next_block_index;
                    next_block_index += 1;
                    live_tool_indexes.insert(index, block_idx);
                    send_chunk(
                        json!({"type": "block-start", "index": block_idx, "blockType": "tool-call"}),
                    );
                    tool_calls.insert(
                        index,
                        ToolAcc {
                            id,
                            name,
                            arguments: String::new(),
                            block_index: block_idx,
                        },
                    );
                }
                StreamEvent::ToolCallArgsDelta { index, delta } => {
                    if let Some(acc) = tool_calls.get_mut(&index) {
                        acc.arguments.push_str(&delta);
                        let block_idx = acc.block_index;
                        send_chunk(json!({
                            "type": "tool-call-delta",
                            "index": block_idx,
                            "id": acc.id,
                            "name": acc.name,
                            "argumentsDelta": delta,
                        }));
                    }
                }
                StreamEvent::ToolCallEnd { index } => {
                    if let Some(acc) = tool_calls.get(&index) {
                        send_chunk(json!({
                            "type": "block-end",
                            "index": acc.block_index,
                            "block": {"type": "tool-call", "id": acc.id, "name": acc.name, "arguments": acc.arguments}
                        }));
                    }
                }
                StreamEvent::Usage(u) => usage = u,
                StreamEvent::MessageStop {
                    stop_reason: reason,
                } => stop_reason = reason,
                StreamEvent::Error { code, message } => {
                    return Err(DshError::Provider { code, message });
                }
            }
        }

        let mut blocks = Vec::new();
        if !reasoning.is_empty() || signature.is_some() {
            blocks.push(ContentBlock::Reasoning {
                text: reasoning.clone(),
                signature,
            });
        }
        if !text.is_empty() {
            blocks.push(ContentBlock::Text { text: text.clone() });
        }
        for acc in tool_calls.values() {
            blocks.push(ContentBlock::ToolCall {
                id: acc.id.clone(),
                name: acc.name.clone(),
                arguments: acc.arguments.clone(),
            });
        }
        let message = json!({
            "role": "assistant",
            "content": blocks,
            "source": {"kind": "model", "provider": self.config.provider.name, "model": request_model(&self.config)},
            "id": uuid::Uuid::new_v4().to_string(),
        });
        let event = self.append_live(
            session_id,
            "assistant/message",
            json!({
                "turn": turn,
                "step": step,
                "message": message,
                "usage": {
                    "inputTokens": usage.input_tokens,
                    "outputTokens": usage.output_tokens,
                    "totalTokens": usage.input_tokens + usage.output_tokens,
                    "cacheReadInputTokens": usage.cache_read_input_tokens,
                    "cacheWriteInputTokens": usage.cache_creation_input_tokens,
                    "reasoningTokens": usage.reasoning_tokens,
                }
            }),
            EventOptions {
                surface_op: Some("append".into()),
                ..Default::default()
            },
        )?;
        let seq = event.get("seq").and_then(Value::as_i64).unwrap_or(0);
        self.send_assistant_frame(
            session_id,
            json!({
                "type": "end",
                "attemptId": attempt_id,
                "revision": revision,
                "index": live_index,
                "outcome": {"kind": "committed", "eventType": "assistant/message", "seq": seq}
            }),
        );
        let _ = usage;
        Ok(ModelStep {
            text,
            tool_calls,
            stop_reason,
        })
    }
}

fn request_model(config: &AppConfig) -> String {
    config.provider.model.clone()
}

fn error_code(err: &DshError) -> String {
    match err {
        DshError::Provider { code, .. } => code.clone(),
        other => other.code().to_owned(),
    }
}

struct ToolAcc {
    id: String,
    name: String,
    arguments: String,
    block_index: usize,
}

struct McpProxyTool {
    local_name: String,
    remote_name: String,
    description: String,
    parameters: Value,
    client: Arc<McpClient>,
}

#[async_trait::async_trait]
impl dsh_tools::Tool for McpProxyTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.local_name.clone(),
            description: self.description.clone(),
            parameters: self.parameters.clone(),
        }
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<String> {
        ctx.check_cancelled()?;
        let result = self.client.call_tool(&self.remote_name, args).await?;
        let text = result.text();
        if result.is_error {
            return Err(DshError::Tool(if text.is_empty() {
                "MCP tool reported an error".into()
            } else {
                text
            }));
        }
        Ok(text)
    }
}

fn sanitize_tool_segment(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn expand_mcp_credentials(config: &mut McpServerConfig, credentials: &CredentialsStore) {
    let resolve = |value: &mut String| {
        if !value.contains("${credential:") {
            return;
        }
        let mut out = String::with_capacity(value.len());
        let mut rest = value.as_str();
        while let Some(start) = rest.find("${credential:") {
            out.push_str(&rest[..start]);
            let after = &rest[start + "${credential:".len()..];
            if let Some(end) = after.find('}') {
                let reference = &after[..end];
                if let Some(secret) = credentials.resolve(reference) {
                    out.push_str(&secret);
                }
                rest = &after[end + 1..];
            } else {
                out.push_str(&rest[start..]);
                rest = "";
                break;
            }
        }
        out.push_str(rest);
        *value = out;
    };
    match &mut config.transport {
        dsh_mcp::McpTransportConfig::Stdio {
            command,
            args,
            env,
            cwd,
        } => {
            resolve(command);
            for arg in args {
                resolve(arg);
            }
            for value in env.values_mut() {
                resolve(value);
            }
            if let Some(cwd) = cwd {
                let mut text = cwd.to_string_lossy().to_string();
                resolve(&mut text);
                *cwd = PathBuf::from(text);
            }
        }
        dsh_mcp::McpTransportConfig::Http { url, headers }
        | dsh_mcp::McpTransportConfig::Sse { url, headers } => {
            resolve(url);
            for value in headers.values_mut() {
                resolve(value);
            }
        }
    }
}

struct ModelStep {
    text: String,
    tool_calls: BTreeMap<usize, ToolAcc>,
    stop_reason: Option<String>,
}

fn current_model(log: &SessionLog, config: &AppConfig) -> (String, String, Option<String>) {
    if let Some(selection) = log.model() {
        return (
            selection
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or(&config.provider.name)
                .to_owned(),
            selection
                .get("model")
                .and_then(Value::as_str)
                .unwrap_or(&config.provider.model)
                .to_owned(),
            selection
                .get("reasoningEffort")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| Some(config.provider.reasoning_effort.clone())),
        );
    }
    (
        config.provider.name.clone(),
        config.provider.model.clone(),
        Some(config.provider.reasoning_effort.clone()),
    )
}

fn build_history(log: &SessionLog, max_context_tokens: u64, threshold: f64) -> Vec<ChatMessage> {
    let mut messages = Vec::new();
    let mut tool_names: HashMap<String, String> = HashMap::new();
    for event in &log.events {
        let data = event.get("data").cloned().unwrap_or(Value::Null);
        match event.get("type").and_then(Value::as_str) {
            Some("user/message") => {
                let mut content = Vec::new();
                if let Some(blocks) = data.get("content").and_then(Value::as_array) {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(text) = block.get("text").and_then(Value::as_str) {
                                    content.push(ContentBlock::text(text));
                                }
                            }
                            Some("image") => {
                                if let (Some(media_type), Some(bytes)) = (
                                    block.get("mediaType").and_then(Value::as_str),
                                    block.get("data").and_then(Value::as_str),
                                ) {
                                    content.push(ContentBlock::Image {
                                        media_type: media_type.to_owned(),
                                        data: bytes.to_owned(),
                                        name: block
                                            .get("name")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned),
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if !content.is_empty() {
                    messages.push(ChatMessage {
                        role: Role::User,
                        content,
                        tool_call_id: None,
                        tool_name: None,
                    });
                }
            }
            Some("assistant/message") => {
                let mut content = Vec::new();
                if let Some(blocks) = data.pointer("/message/content").and_then(Value::as_array) {
                    for block in blocks {
                        match block.get("type").and_then(Value::as_str) {
                            Some("text") => {
                                if let Some(text) = block.get("text").and_then(Value::as_str) {
                                    content.push(ContentBlock::text(text));
                                }
                            }
                            Some("reasoning") => {
                                if let Some(text) = block.get("text").and_then(Value::as_str) {
                                    content.push(ContentBlock::Reasoning {
                                        text: text.to_owned(),
                                        signature: block
                                            .get("signature")
                                            .and_then(Value::as_str)
                                            .map(str::to_owned),
                                    });
                                }
                            }
                            Some("tool-call") => {
                                if let (Some(id), Some(name)) = (
                                    block.get("id").and_then(Value::as_str),
                                    block.get("name").and_then(Value::as_str),
                                ) {
                                    tool_names.insert(id.to_owned(), name.to_owned());
                                    content.push(ContentBlock::ToolCall {
                                        id: id.to_owned(),
                                        name: name.to_owned(),
                                        arguments: block
                                            .get("arguments")
                                            .and_then(Value::as_str)
                                            .unwrap_or("{}")
                                            .to_owned(),
                                    });
                                }
                            }
                            _ => {}
                        }
                    }
                }
                if !content.is_empty() {
                    messages.push(ChatMessage::assistant(content));
                }
            }
            Some("tool/result") => {
                let call_id = data
                    .pointer("/message/toolCallId")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let is_error = data
                    .pointer("/message/isError")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let mut text = data
                    .pointer("/message/content")
                    .and_then(Value::as_array)
                    .map(|blocks| {
                        blocks
                            .iter()
                            .filter_map(|b| b.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                if is_error {
                    text = format!("Error: {text}");
                }
                messages.push(ChatMessage::tool_result(
                    call_id.clone(),
                    tool_names
                        .get(&call_id)
                        .cloned()
                        .unwrap_or_else(|| "tool".into()),
                    text,
                ));
            }
            _ => {}
        }
    }
    compact_messages(messages, max_context_tokens, threshold)
}

fn compact_messages(
    messages: Vec<ChatMessage>,
    max_context_tokens: u64,
    threshold: f64,
) -> Vec<ChatMessage> {
    let budget = ((max_context_tokens as f64) * threshold).max(8_000.0) as u64;
    let total: u64 = messages.iter().map(message_tokens).sum();
    if total <= budget || messages.len() <= 2 {
        return messages;
    }
    let mut groups: Vec<Vec<ChatMessage>> = Vec::new();
    for message in messages {
        if groups.is_empty() || message.role == Role::User {
            groups.push(vec![message]);
        } else {
            groups.last_mut().expect("nonempty").push(message);
        }
    }
    let mut dropped = 0usize;
    let mut dropped_tokens = 0u64;
    while groups.len() > 1 {
        let current: u64 = groups.iter().flatten().map(message_tokens).sum();
        if current <= budget {
            break;
        }
        let group = groups.remove(0);
        dropped += group.len();
        dropped_tokens += group.iter().map(message_tokens).sum::<u64>();
    }
    let mut out = Vec::new();
    if dropped > 0 {
        out.push(ChatMessage::user(format!(
            "[Context compacted: {dropped} earlier messages ({dropped_tokens} estimated tokens) were omitted to fit the context window. Continue using the remaining conversation and the system instructions.]"
        )));
    }
    for group in groups {
        out.extend(group);
    }
    out
}

fn message_tokens(message: &ChatMessage) -> u64 {
    let mut total = 4u64;
    for block in &message.content {
        total += match block {
            ContentBlock::Text { text } => estimate_tokens(text),
            ContentBlock::Reasoning { text, .. } => estimate_tokens(text),
            ContentBlock::ToolCall {
                name, arguments, ..
            } => estimate_tokens(name) + estimate_tokens(arguments),
            ContentBlock::Image { data, .. } => (data.len() as u64 / 8).min(4_000),
        };
    }
    total
}

/// Non-interactive single prompt used by `dsh-rs run`.
pub async fn run_headless(
    paths: DshPaths,
    profile: &str,
    cwd: Option<PathBuf>,
    prompt: &str,
) -> Result<()> {
    paths.ensure_base()?;
    let store = SessionStore::new(paths.sessions());
    let bus = EventBus::default();
    let engine = AgentEngine::new(paths.clone(), profile, store.clone(), bus)?;
    let _ = engine.register_configured_mcp().await;
    let cwd = cwd.unwrap_or(std::env::current_dir()?);
    std::fs::create_dir_all(&cwd)?;
    let log = store.create(&cwd, Some("standard".into()))?;
    let input = PromptInput {
        text: prompt.to_owned(),
        images: Vec::new(),
    };
    let output = engine.run_turn(&log.header.id, input).await?;
    println!("{output}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use dsh_core::{PermissionMode, Pricing, ProviderConfig, ToolPolicy};
    use dsh_provider::LanguageModel;
    use futures_util::stream::BoxStream;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct MockModel {
        calls: AtomicUsize,
        seen_requests: Mutex<Vec<LlmRequest>>,
        mode: MockMode,
    }

    enum MockMode {
        ToolThenDone,
        Error,
        Hang,
    }

    #[async_trait]
    impl LanguageModel for MockModel {
        async fn stream(
            &self,
            request: LlmRequest,
        ) -> Result<BoxStream<'static, Result<StreamEvent>>> {
            let call = self.calls.fetch_add(1, Ordering::SeqCst);
            self.seen_requests.lock().push(request);
            match self.mode {
                MockMode::Error => Err(DshError::Provider {
                    code: "MISSING_CREDENTIAL".into(),
                    message: "no API key configured".into(),
                }),
                MockMode::Hang => {
                    let stream = futures_util::stream::once(async {
                        tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                        Ok(StreamEvent::MessageStop {
                            stop_reason: Some("end_turn".into()),
                        })
                    });
                    Ok(Box::pin(stream))
                }
                MockMode::ToolThenDone if call == 0 => {
                    let events = vec![
                        Ok(StreamEvent::ReasoningDelta("plan".into())),
                        Ok(StreamEvent::ReasoningSignature("sig-1".into())),
                        Ok(StreamEvent::TextDelta("working".into())),
                        Ok(StreamEvent::ToolCallStart {
                            index: 2,
                            id: "call_1".into(),
                            name: "write".into(),
                        }),
                        Ok(StreamEvent::ToolCallArgsDelta {
                            index: 2,
                            delta: r#"{"file_path":"out.txt","content":"written by rust tool"}"#
                                .into(),
                        }),
                        Ok(StreamEvent::ToolCallEnd { index: 2 }),
                        Ok(StreamEvent::Usage(Usage {
                            input_tokens: 100,
                            output_tokens: 20,
                            cache_read_input_tokens: 60,
                            cache_creation_input_tokens: 10,
                            total_tokens: 120,
                            ..Default::default()
                        })),
                        Ok(StreamEvent::MessageStop {
                            stop_reason: Some("tool_use".into()),
                        }),
                    ];
                    Ok(Box::pin(futures_util::stream::iter(events)))
                }
                MockMode::ToolThenDone => {
                    let events = vec![
                        Ok(StreamEvent::TextDelta("Done".into())),
                        Ok(StreamEvent::Usage(Usage {
                            input_tokens: 140,
                            output_tokens: 5,
                            cache_read_input_tokens: 120,
                            total_tokens: 145,
                            ..Default::default()
                        })),
                        Ok(StreamEvent::MessageStop {
                            stop_reason: Some("end_turn".into()),
                        }),
                    ];
                    Ok(Box::pin(futures_util::stream::iter(events)))
                }
            }
        }

        fn model(&self) -> &str {
            "mock-model"
        }
    }

    fn test_config(max_context_tokens: u64) -> AppConfig {
        AppConfig {
            provider: ProviderConfig {
                name: "deepseek-official".into(),
                model: "mock-model".into(),
                api_key: Some("test-key".into()),
                max_tokens: 4096,
                pricing: Pricing::default(),
                ..ProviderConfig::default()
            },
            tools: ToolPolicy {
                mode: PermissionMode::WorkspaceWrite,
                approval_policy: "never".into(),
                ..ToolPolicy::default()
            },
            max_context_tokens,
            compaction_threshold: 0.8,
            max_steps_per_turn: 8,
            ..AppConfig::default()
        }
    }

    fn setup(
        mode: MockMode,
        max_context_tokens: u64,
    ) -> (AgentEngine, SessionLog, tempfile::TempDir, Arc<MockModel>) {
        let dir = tempfile::tempdir().unwrap();
        let paths = DshPaths::new(dir.path().join("home"));
        let store = SessionStore::new(paths.sessions());
        let bus = EventBus::default();
        let model = Arc::new(MockModel {
            calls: AtomicUsize::new(0),
            seen_requests: Mutex::new(Vec::new()),
            mode,
        });
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let log = store.create(&cwd, Some("standard".into())).unwrap();
        let engine = AgentEngine::with_parts(
            paths,
            test_config(max_context_tokens),
            model.clone(),
            Arc::new(RwLock::new(ToolRegistry::builtin())),
            store,
            bus,
        );
        (engine, log, dir, model)
    }

    #[tokio::test]
    async fn tool_loop_streams_events_and_persists_v4_log() {
        let (engine, log, dir, model) = setup(MockMode::ToolThenDone, 100_000);
        let mut rx = engine.bus.subscribe();
        let mut frames = Vec::new();
        let sid = log.header.id.clone();
        let handle = tokio::spawn({
            let engine = Arc::new(engine);
            let sid = sid.clone();
            async move {
                engine
                    .run_turn(
                        &sid,
                        PromptInput {
                            text: "write a file".into(),
                            images: Vec::new(),
                        },
                    )
                    .await
            }
        });
        loop {
            match rx.recv().await {
                Ok(BusEvent::Session { event, .. }) if event.get("assistant").is_some() => {
                    frames.push(event["assistant"].clone());
                    if frames
                        .iter()
                        .any(|f| f.get("type").and_then(Value::as_str) == Some("end"))
                        && frames
                            .iter()
                            .filter(|f| f.get("type").and_then(Value::as_str) == Some("end"))
                            .count()
                            >= 2
                    {
                        break;
                    }
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        let output = handle.await.unwrap().unwrap();
        assert_eq!(output, "Done");
        assert_eq!(
            std::fs::read_to_string(dir.path().join("project/out.txt")).unwrap(),
            "written by rust tool"
        );
        let log = engine_store(&dir).load(&sid).unwrap();
        let kinds: Vec<&str> = log
            .events
            .iter()
            .filter_map(|e| e.get("type").and_then(Value::as_str))
            .collect();
        assert!(kinds.contains(&"turn/start"));
        assert!(kinds.contains(&"user/message"));
        assert!(kinds.contains(&"assistant/message"));
        assert!(kinds.contains(&"tool/call"));
        assert!(kinds.contains(&"tool/result"));
        assert_eq!(
            kinds.iter().filter(|k| **k == "assistant/message").count(),
            2
        );
        let last = log.events.last().unwrap();
        assert_eq!(last["type"], "turn/end");
        assert_eq!(last["data"]["reason"]["kind"], "completed");
        let first_assistant = log
            .events
            .iter()
            .find(|e| e["type"] == "assistant/message")
            .unwrap();
        let blocks = first_assistant["data"]["message"]["content"]
            .as_array()
            .unwrap();
        assert!(blocks
            .iter()
            .any(|b| b["type"] == "reasoning" && b["signature"] == "sig-1"));
        assert!(blocks
            .iter()
            .any(|b| b["type"] == "tool-call" && b["name"] == "write"));
        let tool_result = log
            .events
            .iter()
            .find(|e| e["type"] == "tool/result")
            .unwrap();
        assert_eq!(tool_result["data"]["message"]["isError"], false);
        assert!(tool_result["data"]["message"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Wrote"));
        let second_request = &model.seen_requests.lock()[1];
        assert!(second_request.messages.iter().any(|m| m.role == Role::Tool));
        assert!(second_request
            .messages
            .iter()
            .any(|m| m.role == Role::Assistant));
        let revisions: Vec<u64> = frames
            .iter()
            .filter(|f| f["type"] == "start")
            .filter_map(|f| f["revision"].as_u64())
            .collect();
        assert_eq!(revisions, vec![1, 2]);
        assert!(frames
            .iter()
            .any(|f| f["type"] == "chunk" && f["chunk"]["type"] == "reasoning-delta"));
        assert!(frames
            .iter()
            .any(|f| f["type"] == "chunk" && f["chunk"]["type"] == "tool-call-delta"));
        assert_eq!(
            frames
                .iter()
                .filter(|f| f["type"] == "end" && f["outcome"]["kind"] == "committed")
                .count(),
            2
        );
        assert!(frames
            .iter()
            .filter(|f| f["type"] == "chunk")
            .all(|f| f.get("index").and_then(Value::as_u64).is_some()));
    }

    #[tokio::test]
    async fn provider_failure_is_recorded_as_error_turn() {
        let (engine, log, dir, _model) = setup(MockMode::Error, 100_000);
        let err = engine
            .run_turn(
                &log.header.id,
                PromptInput {
                    text: "hello".into(),
                    images: Vec::new(),
                },
            )
            .await
            .unwrap_err();
        assert!(matches!(err, DshError::Provider { ref code, .. } if code == "MISSING_CREDENTIAL"));
        let log = engine_store(&dir).load(&log.header.id).unwrap();
        let last = log.events.last().unwrap();
        assert_eq!(last["type"], "turn/end");
        assert_eq!(last["data"]["reason"]["kind"], "error");
        assert_eq!(
            last["data"]["reason"]["error"]["code"],
            "MISSING_CREDENTIAL"
        );
    }

    #[tokio::test]
    async fn cancellation_aborts_running_turn() {
        let (engine, log, dir, _model) = setup(MockMode::Hang, 100_000);
        let engine = Arc::new(engine);
        let sid = log.header.id.clone();
        let handle = tokio::spawn({
            let engine = engine.clone();
            let sid = sid.clone();
            async move {
                engine
                    .run_turn(
                        &sid,
                        PromptInput {
                            text: "wait".into(),
                            images: Vec::new(),
                        },
                    )
                    .await
            }
        });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        engine.cancel(&sid);
        let err = tokio::time::timeout(std::time::Duration::from_secs(5), handle)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(matches!(err, DshError::Cancelled(_)));
        let log = engine_store(&dir).load(&sid).unwrap();
        let last = log.events.last().unwrap();
        assert_eq!(last["type"], "turn/end");
        assert_eq!(last["data"]["reason"]["kind"], "aborted");
    }

    #[tokio::test]
    async fn long_history_is_compacted_without_orphaning_tool_results() {
        let (engine, log, _dir, model) = setup(MockMode::Error, 8_000);
        let store = engine.store.clone();
        for i in 0..40 {
            store.append(&log.header.id, "user/message", json!({"content":[{"type":"text","text":format!("user {i} {}", "x".repeat(500))}]}), EventOptions { surface_op: Some("append".into()), ..Default::default() }).unwrap();
            store.append(&log.header.id, "assistant/message", json!({"turn":1,"step":1,"message":{"role":"assistant","content":[{"type":"text","text":format!("answer {i} {}", "y".repeat(500))}],"source":{"kind":"model","provider":"mock","model":"mock"},"id":format!("a{i}")},"usage":{"inputTokens":10,"outputTokens":10}}), EventOptions { surface_op: Some("append".into()), ..Default::default() }).unwrap();
        }
        let _ = engine
            .run_turn(
                &log.header.id,
                PromptInput {
                    text: "latest question".into(),
                    images: Vec::new(),
                },
            )
            .await;
        let req = &model.seen_requests.lock()[0];
        let first_user = req
            .messages
            .iter()
            .find(|m| m.role == Role::User)
            .unwrap()
            .text();
        assert!(first_user.contains("Context compacted"), "{first_user}");
        assert!(req
            .messages
            .iter()
            .any(|m| m.text().contains("latest question")));
    }

    fn engine_store(dir: &tempfile::TempDir) -> SessionStore {
        SessionStore::new(dir.path().join("home").join("sessions"))
    }
}
