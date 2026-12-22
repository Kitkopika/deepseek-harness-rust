use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use dsh_core::{
    AppConfig, BusEvent, DshError, DshPaths, EventBus, PromptImage, PromptInput, Result,
};
use dsh_storage::session::{EventOptions, SessionLog};
use dsh_storage::{CredentialsStore, SessionStore, SettingsStore, WorkspaceStore};
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::sync::OnceLock;
use tokio_util::sync::CancellationToken;

#[async_trait]
pub trait TurnRunner: Send + Sync {
    async fn run_turn(&self, session_id: &str, prompt: PromptInput) -> Result<()>;
    fn cancel(&self, session_id: &str);
}

pub struct Backend {
    pub paths: DshPaths,
    pub profile: String,
    pub sessions: SessionStore,
    pub settings: SettingsStore,
    pub credentials: CredentialsStore,
    pub workspaces: WorkspaceStore,
    pub bus: EventBus,
    runner: RwLock<Option<Arc<dyn TurnRunner>>>,
    running: Arc<Mutex<HashMap<String, CancellationToken>>>,
}

impl Backend {
    pub fn new(paths: DshPaths, profile: impl Into<String>) -> Result<Self> {
        paths.ensure_base()?;
        let credentials = CredentialsStore::new(paths.credentials_file());
        let settings = SettingsStore::new(paths.clone(), credentials.clone());
        let sessions = SessionStore::new(paths.sessions());
        let workspaces = WorkspaceStore::new(paths.workspace_file());
        let profile = profile.into();
        let backend = Self {
            paths,
            profile,
            sessions,
            settings,
            credentials,
            workspaces,
            bus: EventBus::default(),
            runner: RwLock::new(None),
            running: Arc::new(Mutex::new(HashMap::new())),
        };
        Ok(backend)
    }

    pub fn set_runner(&self, runner: Arc<dyn TurnRunner>) {
        *self.runner.write() = Some(runner);
    }

    pub fn app_config(&self) -> AppConfig {
        self.settings.app_config(&self.profile)
    }

    pub fn ensure_default_workspace(&self) -> Result<String> {
        let doc = self.workspaces.load_doc();
        if let Some(id) = doc
            .pointer("/global/defaultWorkspaceId")
            .and_then(Value::as_str)
        {
            if doc.pointer(&format!("/tables/workspaces/{id}")).is_some() {
                return Ok(id.to_owned());
            }
        }
        let preferred = self.paths.default_workspace();
        match self.workspaces.ensure_default(&preferred) {
            Ok(id) => Ok(id),
            Err(first_error) => {
                let fallback = self
                    .paths
                    .home()
                    .join("workspaces")
                    .join("default-workspace");
                tracing::warn!(path = %preferred.display(), error = %first_error, "default Documents workspace unavailable; using harness-home workspace");
                self.workspaces.ensure_default(&fallback)
            }
        }
    }

    pub fn workspaces_baseline(&self) -> Value {
        let doc = self.workspaces.load_doc();
        let order: Vec<String> = doc
            .pointer("/global/workspaceIds")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let table = doc.pointer("/tables/workspaces").and_then(Value::as_object);
        let mut items = Vec::new();
        if let Some(table) = table {
            let mut push = |id: &str, row: &Value| {
                let Some(path) = row.get("path").and_then(Value::as_str) else {
                    return;
                };
                let title = row
                    .get("title")
                    .and_then(Value::as_str)
                    .unwrap_or("workspace");
                let now = chrono::Utc::now().to_rfc3339();
                items.push(json!({
                    "workspaceId": id,
                    "path": path,
                    "title": title,
                    "sessionIds": row.get("sessionIds").cloned().unwrap_or_else(|| json!([])),
                    "createdAt": row.get("createdAt").and_then(Value::as_str).unwrap_or(&now),
                    "updatedAt": row.get("updatedAt").and_then(Value::as_str).unwrap_or(&now),
                }));
            };
            for id in &order {
                if let Some(row) = table.get(id) {
                    push(id, row);
                }
            }
            for (id, row) in table {
                if !order.contains(id) {
                    push(id, row);
                }
            }
        }
        json!({
            "items": items,
            "archivedSessionIds": doc.pointer("/global/archivedSessionIds").cloned().unwrap_or_else(|| json!([])),
            "pinnedSessionIds": doc.pointer("/global/pinnedSessionIds").cloned().unwrap_or_else(|| json!([])),
        })
    }

    pub fn workspace_views(&self) -> Vec<Value> {
        self.workspaces_baseline()
            .get("items")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    }

    pub fn workspace_path(&self, workspace_id: Option<&str>) -> Option<PathBuf> {
        if let Some(id) = workspace_id {
            if let Some(path) = self.workspaces.path_of(id) {
                return Some(PathBuf::from(path));
            }
        }
        let baseline = self.workspaces_baseline();
        baseline
            .pointer("/items/0/path")
            .and_then(Value::as_str)
            .map(PathBuf::from)
    }

    pub fn create_workspace(&self, path: &str, title: Option<&str>) -> Result<Value> {
        let normalized = normalize_path(path);
        if let Some(existing) = self.workspace_views().into_iter().find(|w| {
            normalize_path(w.get("path").and_then(Value::as_str).unwrap_or_default()) == normalized
        }) {
            return Ok(json!({"workspace": existing, "created": false}));
        }
        let created = self.workspaces.create(path, title)?;
        let id = created
            .get("workspaceId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.bus.send(BusEvent::WorkspaceChanged);
        let view = self
            .workspace_views()
            .into_iter()
            .find(|w| w.get("workspaceId").and_then(Value::as_str) == Some(id.as_str()))
            .unwrap_or(created);
        Ok(json!({"workspace": view, "created": true}))
    }

    pub fn create_session(
        &self,
        requested_cwd: Option<&str>,
        workspace_id: Option<&str>,
        agent_preset: Option<&str>,
        requested_id: Option<&str>,
    ) -> Result<Value> {
        let preset = agent_preset.unwrap_or("standard").to_owned();
        if let Some(id) = requested_id {
            if let Ok(log) = self.sessions.load(id) {
                if log.is_blank() {
                    return Ok(
                        json!({"sessionId": log.header.id, "agentPreset": log.header.agent_preset}),
                    );
                }
            }
        }
        let cwd = requested_cwd
            .map(PathBuf::from)
            .or_else(|| {
                workspace_id
                    .and_then(|id| self.workspaces.path_of(id))
                    .map(PathBuf::from)
            })
            .or_else(|| self.workspace_path(None))
            .unwrap_or_else(|| self.paths.default_workspace());
        std::fs::create_dir_all(&cwd)?;
        let log = self.sessions.create(&cwd, Some(preset.clone()))?;
        let config = self.app_config();
        let mode = match config.tools.mode {
            dsh_core::PermissionMode::ReadOnly => "read-only",
            dsh_core::PermissionMode::WorkspaceWrite => "workspace-write",
            dsh_core::PermissionMode::DangerFullAccess => "danger-full-access",
        };
        let _ = self.sessions.append(
            &log.header.id,
            "permission/preset",
            json!({"preset": mode}),
            EventOptions::default(),
        );
        let _ = self.sessions.append(
            &log.header.id,
            "sandbox/mode",
            json!({"mode": mode}),
            EventOptions::default(),
        );
        let _ = self.sessions.append(
            &log.header.id,
            "approval/policy",
            json!({"policy": config.tools.approval_policy}),
            EventOptions::default(),
        );
        if let Some(ws) = workspace_id {
            let _ = self.workspaces.attach_session_to(ws, &log.header.id);
        } else {
            let _ = self
                .workspaces
                .attach_session(&log.header.id, &cwd.to_string_lossy());
        }
        self.bus.send(BusEvent::WorkspaceChanged);
        let summary = self.session_summary(&log);
        self.bus.send(BusEvent::SessionAdded { summary });
        Ok(json!({"sessionId": log.header.id, "agentPreset": preset}))
    }

    pub fn load_session(&self, id: &str) -> Result<SessionLog> {
        self.sessions.load(id)
    }

    pub fn session_running(&self, id: &str) -> bool {
        self.running.lock().contains_key(id)
    }

    pub fn session_summary(&self, log: &SessionLog) -> Value {
        let running = self.session_running(&log.header.id);
        let blank = log.is_blank();
        let projections = json!({
            "kind": "sequenced",
            "asOfSeq": log.last_seq().unwrap_or(-1),
            "values": self.summary_projection_values(log, blank),
        });
        json!({
            "sessionId": log.header.id,
            "updatedAt": log.updated_at(),
            "agentAvailable": true,
            "formatStatus": "current",
            "running": running,
            "blank": blank,
            "cwd": log.header.cwd,
            "projections": projections,
        })
    }

    pub fn list_sessions(&self) -> Result<Vec<Value>> {
        let mut items = Vec::new();
        for meta in self.sessions.list()? {
            if let Ok(log) = self.sessions.load(&meta.header.id) {
                items.push(self.session_summary(&log));
            }
        }
        Ok(items)
    }

    fn summary_projection_values(&self, log: &SessionLog, blank: bool) -> Value {
        let full = self.projection_values(log, blank);
        json!({
            "userQuestions": full.get("userQuestions").cloned().unwrap_or_else(|| json!({"active": [], "settled": []})),
            "sessionListMetadata": full.get("sessionListMetadata").cloned().unwrap_or_else(|| json!({"blank": blank, "lastPromptAt": null})),
            "tokenUsage": full.get("tokenUsage").cloned().unwrap_or_else(|| json!({"uncachedInputTokens": 0, "outputTokens": 0, "cacheReadTokens": 0, "cacheWriteTokens": 0})),
            "title": full.get("title").cloned().unwrap_or(Value::Null),
            "agentPreset": full.get("agentPreset").cloned().unwrap_or(Value::Null),
            "goal": Value::Null,
            "workingDirectory": full.get("workingDirectory").cloned().unwrap_or(Value::Null),
            "modelSelection": full.get("modelSelection").cloned().unwrap_or_else(|| json!({"lastUsed": null, "next": null})),
            "permissions": full.get("permissions").cloned().unwrap_or_else(|| json!({"currentValue": "workspace-write"})),
            "agentPresetSelectable": true,
            "inbox": {"next-turn": [], "next-step": []},
            "subagentCatalog": [],
            "subagentTiming": {"settledMs": 0},
            "subagent": Value::Null,
            "agentTeam": {"enabled": false, "tasks": []},
            "plan": {"active": false, "pending": false},
            "conversationContinuation": Value::Null,
        })
    }

    pub fn projection_values(&self, log: &SessionLog, blank: bool) -> Value {
        let mut turns = 0u64;
        let mut steps = 0u64;
        let mut uncached = 0u64;
        let mut output = 0u64;
        let mut cache_read = 0u64;
        let mut cache_write = 0u64;
        let mut last_prompt_at: Option<i64> = None;
        let mut permission = None;
        let mut model_next = None;
        let mut model_last = None;
        for event in &log.events {
            let kind = event
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let data = event.get("data").cloned().unwrap_or(Value::Null);
            match kind {
                "turn/start" => turns += 1,
                "step/start" => steps += 1,
                "user/message" => last_prompt_at = event.get("time").and_then(Value::as_i64),
                "permission/preset" => {
                    permission = data
                        .get("preset")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                }
                "model/selection" => {
                    model_next = Some(data.clone());
                    model_last = Some(data);
                }
                "assistant/message" => {
                    if let Some(usage) = data.get("usage") {
                        let input = usage
                            .get("inputTokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let out = usage
                            .get("outputTokens")
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let read = usage
                            .get("cacheReadInputTokens")
                            .or_else(|| usage.get("cacheReadTokens"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        let write = usage
                            .get("cacheWriteInputTokens")
                            .or_else(|| usage.get("cacheWriteTokens"))
                            .and_then(Value::as_u64)
                            .unwrap_or(0);
                        cache_read += read;
                        cache_write += write;
                        uncached += input.saturating_sub(read + write);
                        output += out;
                    }
                }
                _ => {}
            }
        }
        let title = log.title().map(Value::String).unwrap_or(Value::Null);
        let working_dir = log.header.cwd.clone();
        let preset = log
            .header
            .agent_preset
            .clone()
            .or_else(|| Some("standard".into()));
        let model_selection = json!({"lastUsed": model_last, "next": model_next});
        json!({
            "sessionStats": {"turns": turns, "steps": steps, "llmMs": 0, "toolMs": 0, "ttftMs": 0, "ttftSteps": 0, "decodeMs": 0, "decodeTokens": 0},
            "turnOutline": [],
            "userQuestions": {"active": [], "settled": []},
            "sessionListMetadata": {"blank": blank, "lastPromptAt": last_prompt_at},
            "tokenUsage": {"uncachedInputTokens": uncached, "outputTokens": output, "cacheReadTokens": cache_read, "cacheWriteTokens": cache_write},
            "title": title,
            "agentPreset": preset,
            "goal": null,
            "actionCards": {"proposals": {}, "decisions": {}},
            "contextPressure": {},
            "workingDirectory": working_dir,
            "modelSelection": model_selection,
            "permissions": {"currentValue": permission.unwrap_or_else(|| "workspace-write".into())},
            "agentPresetSelectable": true,
            "contextBreakdown": {"systemTokens": 0, "toolsTokens": 0, "messageTokens": 0},
            "workingDirectoryHost": null,
            "inbox": {"next-turn": [], "next-step": []},
            "subagentCatalog": [],
            "subagentTiming": {"settledMs": 0},
            "subagent": null,
            "agentTeam": {"enabled": false, "tasks": []},
            "todos": null,
            "plan": {"active": false, "pending": false},
            "conversationContinuation": null,
            "imageLimits": {
                "maxImageBytes": 52428800,
                "maxImagesPerMessage": 20,
                "maxMessageImageBytes": 209715200,
                "maxImagePixels": 64000000,
                "maxImageDimension": 65535,
                "mediaTypes": ["image/png", "image/jpeg", "image/webp", "image/gif"]
            }
        })
    }

    pub fn header_wire(log: &SessionLog) -> Value {
        let mut value = json!({
            "version": log.header.version,
            "id": log.header.id,
            "createdAt": log.header.created_at,
            "cwd": log.header.cwd,
            "isSeeded": log.header.is_seeded,
            "delegationDepth": log.header.delegation_depth,
        });
        if let Some(preset) = &log.header.agent_preset {
            value["agentPreset"] = json!(preset);
        }
        value
    }

    pub fn records(events: &[Value]) -> Vec<Value> {
        events
            .iter()
            .map(|event| json!({"type": "event", "event": event}))
            .collect()
    }

    pub fn follow_snapshot(&self, log: &SessionLog) -> Value {
        let blank = log.is_blank();
        let cursor = log.last_seq().unwrap_or(-1);
        json!({
            "type": "snapshot",
            "header": Self::header_wire(log),
            "projections": {"asOfSeq": cursor, "values": self.projection_values(log, blank)},
            "cursor": cursor,
            "records": Self::records(&log.events),
            "hasMore": false,
            "assistantStream": {"revision": 0},
        })
    }

    pub fn projections_value(&self, log: &SessionLog) -> Value {
        json!({
            "kind": "sequenced",
            "asOfSeq": log.last_seq().unwrap_or(-1),
            "values": self.projection_values(log, log.is_blank()),
        })
    }

    pub fn state_value(&self, id: &str) -> Result<Value> {
        let log = self.load_session(id)?;
        Ok(json!({
            "cursor": log.last_seq().unwrap_or(-1),
            "active": true,
            "running": self.session_running(id),
            "queue": [],
            "pendingInput": [],
        }))
    }

    pub fn events_page(&self, id: &str, request: &Value) -> Result<Value> {
        let log = self.load_session(id)?;
        let through = request.get("throughSeq").and_then(Value::as_i64);
        let before = request.get("beforeSeq").and_then(Value::as_i64);
        let cursor = through.or_else(|| log.last_seq()).unwrap_or(-1);
        let mut records = Vec::new();
        for event in &log.events {
            let seq = event.get("seq").and_then(Value::as_i64).unwrap_or(-1);
            if seq > cursor || before.map(|b| seq >= b).unwrap_or(false) {
                continue;
            }
            records.push(json!({"type": "event", "event": event}));
        }
        Ok(json!({"cursor": cursor, "records": records, "hasMore": false}))
    }

    pub fn select_model(
        &self,
        session_id: &str,
        provider: &str,
        model: &str,
        effort: Option<&str>,
    ) -> Result<Value> {
        self.load_session(session_id)?;
        let mut data = json!({"provider": provider, "model": model});
        if let Some(effort) = effort {
            data["reasoningEffort"] = json!(effort);
        }
        self.sessions.append(
            session_id,
            "model/selection",
            data.clone(),
            EventOptions::default(),
        )?;
        self.notify_projection(session_id);
        Ok(json!({"selected": data}))
    }

    pub fn rename_session(&self, session_id: &str, title: &str) -> Result<Value> {
        self.load_session(session_id)?;
        let title = title.trim();
        if title.is_empty() {
            return Err(DshError::Other(
                "session/title-invalid: title is empty".into(),
            ));
        }
        let event = self.sessions.append(
            session_id,
            "session/title",
            json!({"title": title, "source": {"kind": "user"}}),
            EventOptions::default(),
        )?;
        self.notify_projection(session_id);
        Ok(json!({"title": title, "seq": event.get("seq").cloned().unwrap_or(json!(0))}))
    }

    pub fn fork_session(&self, session_id: &str, at_seq: Option<i64>) -> Result<Value> {
        let child = self.sessions.fork(session_id, at_seq)?;
        let _ = self
            .workspaces
            .attach_session(&child.header.id, &child.header.cwd);
        self.bus.send(BusEvent::SessionAdded {
            summary: self.session_summary(&child),
        });
        Ok(json!({"sessionId": child.header.id}))
    }

    pub fn notify_projection(&self, session_id: &str) {
        if let Ok(log) = self.load_session(session_id) {
            let values = self.projection_values(&log, log.is_blank());
            let changes: Vec<Value> = values
                .as_object()
                .map(|m| m.iter().map(|(k, v)| json!({"key": k, "val": v})).collect())
                .unwrap_or_default();
            let frame = json!({
                "type": "projection",
                "sessionId": session_id,
                "seq": log.last_seq().unwrap_or(-1),
                "changes": changes,
            });
            self.bus.send(BusEvent::Session {
                session_id: session_id.to_owned(),
                event: json!({"control": frame}),
            });
        }
    }

    pub fn prompt(&self, session_id: &str, request: &Value) -> Result<Value> {
        let log = self.load_session(session_id)?;
        let content = request
            .get("content")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut text_parts = Vec::new();
        let mut images = Vec::new();
        for part in content {
            match part.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        text_parts.push(text.to_owned());
                    }
                }
                Some("image") => {
                    let media_type = part
                        .get("mediaType")
                        .and_then(Value::as_str)
                        .unwrap_or("image/png");
                    let data = part.get("data").and_then(Value::as_str).unwrap_or_default();
                    if !matches!(
                        media_type,
                        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                    ) || data.is_empty()
                    {
                        return Err(DshError::Other(
                            "session/attachment-invalid: invalid image content".into(),
                        ));
                    }
                    images.push(PromptImage {
                        media_type: media_type.to_owned(),
                        data: data.to_owned(),
                        name: part.get("name").and_then(Value::as_str).map(str::to_owned),
                    });
                }
                Some("file") => {
                    return Err(DshError::Other("session/attachment-invalid: file upload receipts are not supported by this build".into()));
                }
                _ => {}
            }
        }
        let text = text_parts.join("\n");
        if text.trim().is_empty() && images.is_empty() {
            return Err(DshError::Other(
                "gateway/bad-request: prompt content must include text or an attachment".into(),
            ));
        }
        let runner = self
            .runner
            .read()
            .clone()
            .ok_or_else(|| DshError::Provider {
                code: "AGENT_UNAVAILABLE".into(),
                message: "agent runner is not configured".into(),
            })?;
        let session_id_owned = log.header.id.clone();
        let cancel = CancellationToken::new();
        {
            let mut running = self.running.lock();
            if running.contains_key(&session_id_owned) {
                return Err(DshError::Other(
                    "session/agent-busy: session already has a running turn".into(),
                ));
            }
            running.insert(session_id_owned.clone(), cancel.clone());
        }
        self.bus.send(BusEvent::SessionStatus {
            session_id: session_id_owned.clone(),
            running: true,
        });
        let bus = self.bus.clone();
        let running_map = self.running.clone();
        let sid = session_id_owned.clone();
        tokio::spawn(async move {
            let result = tokio::select! {
                _ = cancel.cancelled() => Err(DshError::Cancelled("cancelled by user".into())),
                res = runner.run_turn(&sid, PromptInput { text, images }) => res,
            };
            if let Err(err) = &result {
                let message = err.to_string();
                if !matches!(err, DshError::Cancelled(_)) {
                    bus.emit("api-session/error", vec![json!(sid), json!(message)]);
                }
            }
            running_map.lock().remove(&sid);
            bus.send(BusEvent::SessionStatus {
                session_id: sid,
                running: false,
            });
        });
        Ok(json!({"accepted": true}))
    }

    pub fn cancel(&self, session_id: &str) -> Result<Value> {
        if let Some(token) = self.running.lock().get(session_id) {
            token.cancel();
        }
        if let Some(runner) = self.runner.read().clone() {
            runner.cancel(session_id);
        }
        Ok(json!({"accepted": true}))
    }

    pub fn emit_forwarded(&self, event: &str, args: Vec<Value>) {
        self.bus.emit(event, args);
    }

    fn settings_templates() -> &'static Value {
        static TEMPLATES: OnceLock<Value> = OnceLock::new();
        TEMPLATES.get_or_init(|| {
            serde_json::from_str(include_str!("settings_schema.json"))
                .expect("embedded settings schema is valid JSON")
        })
    }

    fn default_user_section(ns: &str) -> Value {
        match ns {
            "ui-settings-general" => json!({"welcomeNoticeVersion": "2026-09-28.1"}),
            "ui-settings-models" => json!({"credentialOnboarding": false}),
            "ui-settings-account" => json!({
                "version": 1,
                "step": "done",
                "purpose": "both",
                "process": "standard",
                "completion": "skipped",
                "usage": "compact",
                "developerTools": false
            }),
            _ => json!({}),
        }
    }

    pub fn settings_namespace(&self, ns: &str) -> Option<Value> {
        let templates = Self::settings_templates();
        let template = templates
            .get("namespaces")
            .and_then(Value::as_array)?
            .iter()
            .find(|n| n.get("ns").and_then(Value::as_str) == Some(ns))?;
        let doc = self.settings.load();
        let user = doc
            .pointer(&format!("/namespaces/{ns}"))
            .cloned()
            .unwrap_or_else(|| Self::default_user_section(ns));
        let base = template.get("base").cloned().unwrap_or_else(|| json!({}));
        let mut value = base.clone();
        deep_merge(&mut value, user.clone());
        Some(json!({
            "ns": ns,
            "autoGenerate": template.get("autoGenerate").cloned().unwrap_or(json!(false)),
            "schema": template.get("schema").cloned().unwrap_or_else(|| json!({})),
            "value": value,
            "base": base,
            "user": user,
            "applies": template.get("applies").cloned().unwrap_or(json!("live")),
            "secrets": template.get("secrets").cloned().unwrap_or_else(|| json!([])),
            "revision": 1,
        }))
    }

    pub fn settings_describe(&self) -> Value {
        let namespaces: Vec<Value> = Self::settings_templates()
            .get("namespaces")
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|n| n.get("ns").and_then(Value::as_str))
                    .filter_map(|ns| self.settings_namespace(ns))
                    .collect()
            })
            .unwrap_or_default();
        json!({"writable": true, "hasDocument": true, "namespaces": namespaces})
    }

    pub fn settings_write(&self, ns: &str, section: Value, replace: bool) -> Result<Value> {
        let current = self
            .settings_namespace(ns)
            .ok_or_else(|| DshError::NotFound(format!("settings namespace {ns}")))?;
        let existing = current.get("user").cloned().unwrap_or_else(|| json!({}));
        let mut merged = existing;
        if replace {
            merged = section;
        } else {
            deep_merge(&mut merged, section);
        }
        let patch = json!({"namespaces": {ns: merged}});
        self.settings.update(&patch)?;
        self.bus
            .emit("settings/document-updated", vec![json!(ns), json!(1)]);
        self.settings_namespace(ns)
            .ok_or_else(|| DshError::NotFound(format!("settings namespace {ns}")))
    }
}

fn normalize_path(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_lowercase()
}

fn deep_merge(target: &mut Value, patch: Value) {
    match (target, patch) {
        (Value::Object(t), Value::Object(p)) => {
            for (key, value) in p {
                match t.get_mut(&key) {
                    Some(existing) => deep_merge(existing, value),
                    None => {
                        t.insert(key, value);
                    }
                }
            }
        }
        (target, patch) => *target = patch,
    }
}
