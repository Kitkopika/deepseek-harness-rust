use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use dsh_core::{DshError, Result};
use dsh_extensions::{PluginManager, SkillCatalog};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::backend::Backend;
use crate::AppState;

#[derive(Debug, Deserialize)]
struct ClientRequest {
    #[serde(rename = "type")]
    kind: String,
    #[serde(rename = "rpcId")]
    rpc_id: String,
    method: String,
    payload: Value,
}

pub async fn rpc_post(
    State(state): State<AppState>,
    Path(endpoint): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let media_type = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    if media_type != "application/json" {
        return (
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "content type must be application/json",
        )
            .into_response();
    }
    let request: ClientRequest = match serde_json::from_slice(&body) {
        Ok(value) => value,
        Err(_) => return (StatusCode::BAD_REQUEST, "body is not JSON").into_response(),
    };
    if request.kind != "client-request" {
        return envelope(
            &request.rpc_id,
            Err(DshError::Protocol("invalid client-request message".into())),
        );
    }
    if request.method != endpoint {
        return envelope(
            &request.rpc_id,
            Err(DshError::Other(format!(
                "gateway/bad-request: method {:?} does not match endpoint {:?}",
                request.method, endpoint
            ))),
        );
    }
    let args = request
        .payload
        .get("args")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match dispatch(&state, &endpoint, &args).await {
        Ok(Some(value)) => envelope(&request.rpc_id, Ok(value)),
        Ok(None) => (StatusCode::NOT_FOUND, "not found").into_response(),
        Err(err) => envelope(&request.rpc_id, Err(err)),
    }
}

fn envelope(rpc_id: &str, result: Result<Value>) -> Response {
    let result = match result {
        Ok(value) => json!({"ok": true, "value": value}),
        Err(err) => json!({
            "ok": false,
            "error": {
                "code": err.code(),
                "message": err.to_string(),
                "details": err.details(),
            }
        }),
    };
    let body = json!({"type": "server-response", "rpcId": rpc_id, "result": result});
    axum::Json(body).into_response()
}

fn request(args: &Value) -> &Value {
    args.get("request").unwrap_or(args)
}

fn session_id_of(value: &Value) -> Option<&str> {
    value
        .get("sessionId")
        .or_else(|| value.pointer("/address/sessionId"))
        .or_else(|| value.pointer("/address/childSessionId"))
        .and_then(Value::as_str)
}

fn bad_request(message: impl Into<String>) -> DshError {
    DshError::Protocol(format!("gateway/bad-request: {}", message.into()))
}

async fn dispatch(state: &AppState, endpoint: &str, args: &Value) -> Result<Option<Value>> {
    let backend = &state.backend;
    let value = match endpoint {
        "session/list" => json!({"items": backend.list_sessions()?}),
        "session/create" => {
            let req = request(args);
            backend.create_session(
                req.get("cwd").and_then(Value::as_str),
                req.get("workspaceId").and_then(Value::as_str),
                req.get("agentPreset").and_then(Value::as_str),
                req.get("sessionId").and_then(Value::as_str),
            )?
        }
        "session/state" => {
            let req = request(args);
            let sid = session_id_of(req).ok_or_else(|| bad_request("missing sessionId"))?;
            backend.state_value(sid)?
        }
        "session/events" | "session/page" => {
            let req = request(args);
            let sid = session_id_of(req).ok_or_else(|| bad_request("missing sessionId"))?;
            backend.events_page(sid, req)?
        }
        "session/projections" => {
            let req = request(args);
            let sid = session_id_of(req).ok_or_else(|| bad_request("missing sessionId"))?;
            match backend.load_session(sid) {
                Ok(log) => backend.projections_value(&log),
                Err(DshError::NotFound(_)) => Value::Null,
                Err(err) => return Err(err),
            }
        }
        "session/search" => {
            let query = request(args)
                .get("query")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let mut items = Vec::new();
            if !query.trim().is_empty() {
                for log in backend.list_sessions()?.iter().filter_map(|s| {
                    s.get("sessionId")
                        .and_then(Value::as_str)
                        .and_then(|id| backend.load_session(id).ok())
                }) {
                    let mut snippet = None;
                    for event in log.events.iter().rev() {
                        let text = event
                            .pointer("/data/content")
                            .and_then(Value::as_array)
                            .and_then(|blocks| {
                                blocks
                                    .iter()
                                    .find_map(|b| b.get("text").and_then(Value::as_str))
                            })
                            .or_else(|| {
                                event
                                    .pointer("/data/message/content")
                                    .and_then(Value::as_array)
                                    .and_then(|b| {
                                        b.iter().find_map(|x| x.get("text").and_then(Value::as_str))
                                    })
                            });
                        if let Some(text) = text {
                            if text.to_lowercase().contains(&query.to_lowercase()) {
                                let mut snip: String = text.chars().take(240).collect();
                                if text.chars().count() > 240 {
                                    snip.push('…');
                                }
                                snippet = Some(snip);
                                break;
                            }
                        }
                    }
                    if let Some(snippet) = snippet {
                        items.push(json!({"sessionId": log.header.id, "snippet": snippet}));
                        if items.len() >= 20 {
                            break;
                        }
                    }
                }
            }
            json!({"items": items, "hasMore": false})
        }
        "session/selectModel" => {
            let req = request(args);
            let sid = session_id_of(req).ok_or_else(|| bad_request("missing sessionId"))?;
            let provider = req
                .get("provider")
                .and_then(Value::as_str)
                .unwrap_or("deepseek-official");
            let model = req
                .get("model")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing model"))?;
            backend.select_model(
                sid,
                provider,
                model,
                req.get("reasoningEffort").and_then(Value::as_str),
            )?
        }
        "session/rename" => {
            let req = request(args);
            let sid = session_id_of(req).ok_or_else(|| bad_request("missing sessionId"))?;
            let title = req
                .get("title")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing title"))?;
            backend.rename_session(sid, title)?
        }
        "session/fork" => {
            let req = request(args);
            let sid = session_id_of(req).ok_or_else(|| bad_request("missing sessionId"))?;
            backend.fork_session(sid, req.get("atSeq").and_then(Value::as_i64))?
        }
        "session/prompt" => {
            let req = request(args);
            let sid = session_id_of(req).ok_or_else(|| bad_request("missing sessionId"))?;
            backend.prompt(sid, req)?
        }
        "session/cancel" => {
            let req = request(args);
            let sid = session_id_of(req).ok_or_else(|| bad_request("missing sessionId"))?;
            backend.cancel(sid)?
        }
        "session/updateQueue" => json!({"accepted": true}),
        "session/wait" => {
            let req = request(args);
            let sid = session_id_of(req).ok_or_else(|| bad_request("missing sessionId"))?;
            let timeout = req
                .get("timeoutMs")
                .and_then(Value::as_u64)
                .unwrap_or(30_000)
                .min(30_000);
            let start = std::time::Instant::now();
            loop {
                let running = backend.session_running(sid);
                if !running || start.elapsed().as_millis() as u64 >= timeout {
                    let state = backend.state_value(sid)?;
                    break json!({
                        "reason": if running { "timeout" } else { "idle" },
                        "state": state,
                        "output": {"records": [], "truncated": false},
                    });
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
        "session/attachment" => {
            return Err(DshError::Other(
                "session/attachment-invalid: attachment not found".into(),
            ));
        }
        "skills/list" => {
            let req = request(args);
            let cwd = req
                .get("sessionId")
                .and_then(Value::as_str)
                .and_then(|sid| backend.load_session(sid).ok())
                .map(|log| std::path::PathBuf::from(log.header.cwd))
                .or_else(|| backend.workspace_path(None))
                .unwrap_or_else(|| backend.paths.default_workspace());
            let catalog = SkillCatalog::discover(backend.paths.home(), &cwd)?;
            let skills: Vec<Value> = catalog
                .list()
                .iter()
                .map(|skill| {
                    json!({
                        "name": skill.name,
                        "description": skill.description,
                        "whenToUse": skill.when_to_use,
                        "path": skill.path,
                        "modelInvocable": true,
                    })
                })
                .collect();
            json!({"skills": skills})
        }
        "workspace/follow" => return Ok(None),
        "workspace/initializeDefault" => {
            let id = backend.ensure_default_workspace()?;
            let workspace = backend
                .workspace_views()
                .into_iter()
                .find(|w| w.get("workspaceId").and_then(Value::as_str) == Some(id.as_str()));
            match workspace {
                Some(workspace) => json!({"workspace": workspace}),
                None => Value::Null,
            }
        }
        "workspace/create" => {
            let req = request(args);
            let path = req
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing path"))?;
            backend.create_workspace(path, None)?
        }
        "workspace/rename" => {
            let req = request(args);
            let id = req
                .get("workspaceId")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing workspaceId"))?;
            let title = req
                .get("title")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing title"))?;
            workspace_mutate(backend, |doc| {
                let row = doc
                    .pointer_mut(&format!("/tables/workspaces/{id}"))
                    .and_then(Value::as_object_mut)
                    .ok_or_else(|| DshError::NotFound("workspace".into()))?;
                row.insert("title".into(), json!(title.trim()));
                row.insert("updatedAt".into(), json!(chrono::Utc::now().to_rfc3339()));
                Ok(())
            })?;
            let view = workspace_view(backend, id)
                .ok_or_else(|| DshError::NotFound("workspace".into()))?;
            json!({"workspace": view})
        }
        "workspace/delete" => {
            let req = request(args);
            let id = req
                .get("workspaceId")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing workspaceId"))?;
            workspace_mutate(backend, |doc| {
                if let Some(table) = doc
                    .pointer_mut("/tables/workspaces")
                    .and_then(Value::as_object_mut)
                {
                    table.remove(id);
                }
                if let Some(ids) = doc
                    .pointer_mut("/global/workspaceIds")
                    .and_then(Value::as_array_mut)
                {
                    ids.retain(|v| v.as_str() != Some(id));
                }
                Ok(())
            })?;
            json!({"deleted": true})
        }
        "workspace/insertBefore" => {
            let req = request(args);
            let id = req
                .get("workspaceId")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing workspaceId"))?;
            let before = req.get("beforeWorkspaceId").and_then(Value::as_str);
            let mut ids = workspace_order(backend);
            ids.retain(|x| x != id);
            let index = before
                .and_then(|b| ids.iter().position(|x| x == b))
                .unwrap_or(ids.len());
            ids.insert(index, id.to_owned());
            workspace_mutate(backend, |doc| {
                doc["global"]["workspaceIds"] = json!(&ids);
                Ok(())
            })?;
            json!({"workspaceIds": ids})
        }
        "workspace/insertSessionBefore" => {
            let req = request(args);
            let id = req
                .get("workspaceId")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing workspaceId"))?;
            let sid = req
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing sessionId"))?;
            let before = req.get("beforeSessionId").and_then(Value::as_str);
            workspace_mutate(backend, |doc| {
                let row = doc
                    .pointer_mut(&format!("/tables/workspaces/{id}"))
                    .and_then(Value::as_object_mut)
                    .ok_or_else(|| DshError::NotFound("workspace".into()))?;
                let mut ids: Vec<String> = row
                    .get("sessionIds")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                ids.retain(|x| x != sid);
                let index = before
                    .and_then(|b| ids.iter().position(|x| x == b))
                    .unwrap_or(ids.len());
                ids.insert(index, sid.to_owned());
                row.insert("sessionIds".into(), json!(ids));
                row.insert("updatedAt".into(), json!(chrono::Utc::now().to_rfc3339()));
                Ok(())
            })?;
            let view = workspace_view(backend, id)
                .ok_or_else(|| DshError::NotFound("workspace".into()))?;
            json!({"workspace": view})
        }
        "workspace/archiveSession" | "workspace/unarchiveSession" => {
            let req = request(args);
            let sid = req
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing sessionId"))?;
            let archived = endpoint.ends_with("archiveSession");
            backend.workspaces.set_archived(sid, archived)?;
            backend.bus.send(dsh_core::BusEvent::WorkspaceChanged);
            let ids = backend
                .workspaces_baseline()
                .get("archivedSessionIds")
                .cloned()
                .unwrap_or_else(|| json!([]));
            json!({"archivedSessionIds": ids})
        }
        "workspace/archiveAllSessions" => {
            let req = request(args);
            let id = req
                .get("workspaceId")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing workspaceId"))?;
            let sessions: Vec<String> = backend
                .workspace_views()
                .into_iter()
                .find(|w| w.get("workspaceId").and_then(Value::as_str) == Some(id))
                .and_then(|w| w.get("sessionIds").and_then(Value::as_array).cloned())
                .unwrap_or_default()
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            let mut newly = Vec::new();
            for sid in sessions {
                if !backend.session_running(&sid) {
                    backend.workspaces.set_archived(&sid, true)?;
                    newly.push(sid);
                }
            }
            backend.bus.send(dsh_core::BusEvent::WorkspaceChanged);
            json!({
                "archivedSessionIds": backend.workspaces_baseline().get("archivedSessionIds").cloned().unwrap_or_else(|| json!([])),
                "newlyArchivedSessionIds": newly,
            })
        }
        "workspace/pinSession" | "workspace/unpinSession" => {
            let req = request(args);
            let sid = req
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing sessionId"))?;
            let pin = endpoint.ends_with("pinSession") && !endpoint.ends_with("unpinSession");
            workspace_mutate(backend, |doc| {
                let ids = doc
                    .pointer_mut("/global/pinnedSessionIds")
                    .and_then(Value::as_array_mut)
                    .ok_or_else(|| DshError::Storage("pinnedSessionIds missing".into()))?;
                ids.retain(|v| v.as_str() != Some(sid));
                if pin {
                    ids.insert(0, json!(sid));
                }
                Ok(())
            })?;
            json!({"pinnedSessionIds": backend.workspaces_baseline().get("pinnedSessionIds").cloned().unwrap_or_else(|| json!([]))})
        }
        "settings/describe" => backend.settings_describe(),
        "settings/update" | "settings/replace" | "settings/mutate" => {
            let ns = args.get("ns").and_then(Value::as_str).unwrap_or("rust");
            if endpoint == "settings/update" {
                let patch = args.get("patch").cloned().unwrap_or_else(|| json!({}));
                backend.settings_write(ns, patch, false)?
            } else if endpoint == "settings/replace" {
                let section = args.get("section").cloned().unwrap_or_else(|| json!({}));
                backend.settings_write(ns, section, true)?
            } else {
                let mut section = backend
                    .settings_namespace(ns)
                    .and_then(|v| v.get("user").cloned())
                    .unwrap_or_else(|| json!({}));
                if let Some(ops) = args.get("ops").and_then(Value::as_array) {
                    for op in ops {
                        let path: Vec<&str> = op
                            .get("path")
                            .and_then(Value::as_array)
                            .map(|a| a.iter().filter_map(Value::as_str).collect())
                            .unwrap_or_default();
                        if path.is_empty() {
                            if op.get("op").and_then(Value::as_str) == Some("set") {
                                section = op.get("value").cloned().unwrap_or_else(|| json!({}));
                            }
                            continue;
                        }
                        let value = op.get("value").cloned().unwrap_or(Value::Null);
                        apply_path_op(
                            &mut section,
                            &path,
                            op.get("op").and_then(Value::as_str) == Some("set"),
                            value,
                        );
                    }
                }
                backend.settings_write(ns, section, true)?
            }
        }
        "settings/openSettingsDocument" => json!({"opened": true}),
        "models/catalog" => {
            let cfg = backend.app_config();
            let effort_names = ["off", "low", "high", "max"];
            let efforts: Vec<Value> = effort_names
                .iter()
                .map(|e| json!({"id": e, "name": e}))
                .collect();
            let models: Vec<Value> = ["deepseek-flash", "deepseek-v4-pro"]
                .iter()
                .map(|id| json!({
                    "id": id,
                    "name": if *id == "deepseek-flash" { "DeepSeek V4.1 Flash" } else { "DeepSeek V4 Pro" },
                    "reasoning": {"efforts": efforts, "defaultEffort": cfg.provider.reasoning_effort},
                }))
                .collect();
            let configured = cfg.provider.api_key.is_some();
            json!({
                "default": {"provider": cfg.provider.name, "model": cfg.provider.model},
                "routableProviders": if configured { json!([cfg.provider.name]) } else { json!([]) },
                "groups": [{"id": cfg.provider.name, "name": "DeepSeek API", "models": models}],
                "failures": [],
            })
        }
        "models/initializeDefaultModel" => Value::Null,
        "llm/listProviders" => json!([
            {"id": "deepseek-official", "name": "DeepSeek API"},
            {"id": "deepseek-account", "name": "DeepSeek Account"}
        ]),
        "llm/listConfigurableProviders" => json!([
            {"provider": "deepseek-official", "displayName": "DeepSeek API", "settingsNs": "llm-deepseek", "settingsPath": []}
        ]),
        "llm/discoverModels" => json!({"models": [], "failure": null}),
        "credentials/describe" => {
            let mut out = serde_json::Map::new();
            if let Some(refs) = args.get("refs").and_then(Value::as_array) {
                for reference in refs.iter().filter_map(Value::as_str).take(64) {
                    out.insert(
                        reference.to_owned(),
                        backend.credentials.describe(reference),
                    );
                }
            }
            Value::Object(out)
        }
        "credentials/set" => {
            let reference = args
                .get("ref")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing ref"))?;
            let secret = args
                .get("value")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing value"))?;
            if secret.trim().is_empty() {
                return Err(bad_request("credential value is empty"));
            }
            backend.credentials.set(reference, secret)?;
            backend
                .bus
                .emit("credentials/reference-updated", vec![json!(reference)]);
            Value::Null
        }
        "credentials/unset" => {
            let reference = args
                .get("ref")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing ref"))?;
            backend.credentials.unset(reference)?;
            backend
                .bus
                .emit("credentials/reference-updated", vec![json!(reference)]);
            Value::Null
        }
        "permissionPresets/catalog" => json!({
            "options": [
                {"value": "read-only", "name": "read-only"},
                {"value": "workspace-write", "name": "workspace-write"},
                {"value": "danger-full-access", "name": "danger-full-access"}
            ],
            "defaultOptions": [
                {"value": "read-only", "name": "read-only"},
                {"value": "workspace-write", "name": "workspace-write"},
                {"value": "danger-full-access", "name": "danger-full-access"}
            ],
            "defaultPreset": "workspace-write"
        }),
        "permissionPresets/set" => {
            let req = request(args);
            let sid = session_id_of(req).ok_or_else(|| bad_request("missing sessionId"))?;
            let preset = req
                .get("preset")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing preset"))?;
            if !matches!(
                preset,
                "read-only" | "workspace-write" | "danger-full-access"
            ) {
                return Err(bad_request("unknown permission preset"));
            }
            backend.load_session(sid)?;
            backend.sessions.append(
                sid,
                "permission/preset",
                json!({"preset": preset}),
                dsh_storage::EventOptions::default(),
            )?;
            backend.notify_projection(sid);
            json!({"currentValue": preset})
        }
        "agentPresets/list" => json!({"presets": [
            {"id": "standard", "order": 1, "isDefault": true},
            {"id": "chat", "order": 2, "isDefault": false},
            {"id": "ptc", "order": 3, "isDefault": false},
            {"id": "minimal", "order": 4, "isDefault": false},
            {"id": "cordis", "order": 5, "isDefault": false}
        ]}),
        "agentPresets/select" => {
            json!({"selected": args.get("agentPreset").cloned().unwrap_or(Value::Null)})
        }
        "agentPresets/composed" | "agentPresets/read" => {
            json!({"preset": args.get("agentPreset").and_then(Value::as_str).unwrap_or("standard")})
        }
        "commands/list" => json!({"commands": []}),
        "commands/execute" => json!({"handled": false}),
        "web/listProviders" => json!({"search": [], "fetch": []}),
        "schedule/catalog" => json!([]),
        "schedule/list" => json!({"items": [], "nextCursor": null}),
        "schedule/deliveryLimits" => json!({"maxActive": 50}),
        "pluginInventory/list" => {
            let manager = PluginManager::new(backend.paths.home(), &backend.profile);
            let entries: Vec<Value> = manager
                .list()
                .unwrap_or_default()
                .into_iter()
                .map(|plugin| {
                    json!({
                        "entryId": plugin.id,
                        "moduleName": plugin.name,
                        "enabled": plugin.enabled,
                        "fiberPhase": if plugin.enabled { Some("active") } else { None },
                    })
                })
                .collect();
            json!({"managementAvailable": true, "entries": entries, "agentPresets": []})
        }
        "dynamicCordisRunner/inventory" => json!([]),
        "dynamicCordisRunner/syncInspectManifest" => json!({"ok": true}),
        "pluginEvents/follow" => return Ok(None),
        "pluginManager/listPlugins" => {
            let manager = PluginManager::new(backend.paths.home(), &backend.profile);
            Value::Array(
                manager
                    .list()
                    .unwrap_or_default()
                    .into_iter()
                    .map(|plugin| {
                        json!({
                            "entryId": plugin.id,
                            "moduleName": plugin.name,
                            "enabled": plugin.enabled,
                            "fiberPhase": if plugin.enabled { Some("active") } else { None },
                        })
                    })
                    .collect(),
            )
        }
        "pluginManager/setPluginEnabled" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing id"))?;
            let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            let manager = PluginManager::new(backend.paths.home(), &backend.profile);
            manager.set_enabled(id, enabled)?;
            backend.bus.emit("plugin-manager/changed", vec![]);
            json!({
                "changed": true,
                "application": "restart-required",
                "restartReason": "plugin enablement is read at startup",
                "stage": "enable",
                "target": id,
                "enabled": enabled,
            })
        }
        "pluginManager/listBundles" => json!([]),
        "pluginManager/listVersionExemptions" => json!([]),
        "pluginManager/registries" => json!({"registries": []}),
        "pluginManager/listVersions" => json!({"versions": []}),
        "pluginMarket/listIndexes" => json!([]),
        "pluginMarket/search" => json!({"items": [], "hasMore": false}),
        "remoteConnection/status" => json!({
            "url": state.base_url,
            "availability": "unreachable-host",
            "loginUrlAllowed": true,
            "ticket": "none",
            "pollIntervalMs": 1000
        }),
        "remoteConnection/loginUrl" => {
            return Err(DshError::Other(
                "remote-connection/token-unavailable: remote login is not configured".into(),
            ))
        }
        "deviceHub/reportBrowserDetails"
        | "deviceHub/reportRecognition"
        | "deviceHub/registerSource" => Value::Null,
        "deviceHub/list" => json!([]),
        "account/getState" => {
            json!({"status": "signed-out", "attempt": null, "links": {"usageUrl": "https://platform.deepseek.com/usage", "topUpUrl": "https://platform.deepseek.com/top_up"}})
        }
        "account/getProfile"
        | "account/getBalance"
        | "account/getNotifications"
        | "account/getNotificationContent" => Value::Null,
        "account/reportNotificationEvent" | "account/hasRunningAccountTasks" => json!(false),
        "account/cancelSignIn" | "account/signOut" => {
            json!({"status": "signed-out", "attempt": null, "links": {"usageUrl": "https://platform.deepseek.com/usage", "topUpUrl": "https://platform.deepseek.com/top_up"}})
        }
        "account/startSignIn" => {
            return Err(DshError::Other(
                "account/sign-in-unavailable: DeepSeek account sign-in is not configured".into(),
            ))
        }
        "$events/result" => json!({}),
        "workspaceFiles/list" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or(".");
            let root = workspace_root(
                backend,
                args.get("workspaceFileScopeId")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )?;
            workspace_files_list(&root, path)?
        }
        "workspaceFiles/read" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or_default();
            let root = workspace_root(
                backend,
                args.get("workspaceFileScopeId")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )?;
            workspace_files_read(&root, path, args.get("range"))?
        }
        "workspaceFiles/stat" => {
            let path = args.get("path").and_then(Value::as_str).unwrap_or_default();
            let root = workspace_root(
                backend,
                args.get("workspaceFileScopeId")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )?;
            workspace_files_stat(&root, path)?
        }
        "workspaceFiles/search" => {
            let request = args.get("request").cloned().unwrap_or_else(|| json!({}));
            let root = workspace_root(
                backend,
                args.get("workspaceFileScopeId")
                    .and_then(Value::as_str)
                    .unwrap_or_default(),
            )?;
            workspace_files_search(&root, &request)?
        }
        "desktopFiles/canOpen" => json!({"available": false}),
        "desktopFiles/applications" => json!({"applications": []}),
        "directoryPicker/list" => {
            let home = dirs::home_dir().unwrap_or_else(|| backend.paths.home().to_path_buf());
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| home.to_string_lossy().to_string());
            directory_list(&path, &home)?
        }
        "directoryPicker/createDirectory" => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing path"))?;
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_request("missing name"))?;
            directory_create(path, name)?
        }
        "directoryPicker/pick" => {
            return Err(DshError::Other(
                "directory-picker/unavailable: native picker is not available in this build".into(),
            ))
        }
        "job/list"
        | "job/follow"
        | "terminal/watch"
        | "terminal/retain"
        | "workspaceFiles/changes" => return Ok(None),
        "sessionStatus/mark" => Value::Null,
        "messageFeedback/list" => json!({"items": []}),
        "messageFeedback/put" | "messageFeedback/delete" | "sessionFeedback/record" => Value::Null,
        _ => return Ok(None),
    };
    Ok(Some(value))
}

fn workspace_root(backend: &Backend, scope: &str) -> Result<std::path::PathBuf> {
    if let Ok(log) = backend.load_session(scope) {
        return Ok(std::path::PathBuf::from(log.header.cwd));
    }
    backend
        .workspace_path(None)
        .ok_or_else(|| DshError::NotFound("workspace".into()))
}

fn safe_join(root: &std::path::Path, relative: &str) -> Result<std::path::PathBuf> {
    let candidate = root.join(relative);
    let canonical_root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let canonical = candidate
        .canonicalize()
        .map_err(|_| DshError::NotFound(relative.to_owned()))?;
    if !canonical.starts_with(&canonical_root) {
        return Err(DshError::Permission("path escapes workspace".into()));
    }
    Ok(canonical)
}

fn workspace_files_stat(root: &std::path::Path, path: &str) -> Result<Value> {
    let target = safe_join(root, path)?;
    let meta = std::fs::metadata(&target)?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Ok(
        json!({"absolutePath": target, "version": format!("{}-{}", mtime, meta.len()), "bytes": meta.len()}),
    )
}

fn workspace_files_list(root: &std::path::Path, path: &str) -> Result<Value> {
    let target = safe_join(root, path)?;
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&target)?.flatten() {
        let meta = entry.metadata().ok();
        let name = entry.file_name().to_string_lossy().to_string();
        let kind = if meta.as_ref().map(|m| m.is_dir()).unwrap_or(false) {
            "directory"
        } else {
            "file"
        };
        entries.push(json!({"name": name, "kind": kind, "bytes": meta.as_ref().map(|m| m.len()).unwrap_or(0)}));
    }
    entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!({"path": path, "entries": entries, "truncated": false}))
}

fn workspace_files_read(
    root: &std::path::Path,
    path: &str,
    range: Option<&Value>,
) -> Result<Value> {
    let target = safe_join(root, path)?;
    let text = std::fs::read_to_string(&target)?;
    let lines: Vec<&str> = text.lines().collect();
    let offset = range
        .and_then(|r| r.get("offset"))
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let limit = range
        .and_then(|r| r.get("limit"))
        .and_then(Value::as_u64)
        .unwrap_or(2000)
        .min(2000) as usize;
    let slice: Vec<&str> = lines.iter().skip(offset).take(limit).copied().collect();
    let stat = workspace_files_stat(root, path)?;
    Ok(json!({
        "absolutePath": stat["absolutePath"],
        "version": stat["version"],
        "bytes": stat["bytes"],
        "offset": offset,
        "text": slice.join("\n"),
        "lines": slice.len(),
        "eof": offset + slice.len() >= lines.len(),
    }))
}

fn workspace_files_search(root: &std::path::Path, request: &Value) -> Result<Value> {
    let query = request
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_lowercase();
    let mut items = Vec::new();
    if !query.is_empty() {
        for entry in walkdir::WalkDir::new(root)
            .into_iter()
            .filter_map(|e| e.ok())
            .take(20_000)
        {
            if !entry.file_type().is_file() {
                continue;
            }
            let rel = entry
                .path()
                .strip_prefix(root)
                .unwrap_or(entry.path())
                .to_string_lossy()
                .replace('\\', "/");
            if rel.to_lowercase().contains(&query) {
                items.push(json!({"path": rel, "kind": "file"}));
                if items.len() >= 200 {
                    break;
                }
            }
        }
    }
    Ok(json!({"items": items, "truncated": false}))
}

fn directory_list(path: &str, home: &std::path::Path) -> Result<Value> {
    let target = std::path::Path::new(path);
    if !target.is_absolute() {
        return Err(DshError::Other(format!(
            "directory-picker/unreadable: {path}"
        )));
    }
    let target = target
        .canonicalize()
        .map_err(|_| DshError::Other(format!("directory-picker/unreadable: {path}")))?;
    if !target.is_dir() {
        return Err(DshError::Other(format!(
            "directory-picker/unreadable: {path}"
        )));
    }
    let mut ancestors: Vec<std::path::PathBuf> =
        target.ancestors().map(|p| p.to_path_buf()).collect();
    ancestors.reverse();
    let crumbs: Vec<Value> = ancestors
        .iter()
        .map(|p| {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_else(|| p.to_string_lossy().to_string());
            json!({"name": name, "path": p.to_string_lossy(), "hidden": false})
        })
        .collect();
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(&target)?.flatten() {
        let Ok(meta) = std::fs::metadata(entry.path()) else {
            continue;
        };
        if !meta.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        entries.push(json!({
            "name": name,
            "path": entry.path(),
            "hidden": name.starts_with('.'),
        }));
    }
    entries.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    Ok(json!({
        "path": target.to_string_lossy(),
        "home": home.to_string_lossy(),
        "crumbs": crumbs,
        "entries": entries,
        "truncated": false,
    }))
}

fn directory_create(path: &str, name: &str) -> Result<Value> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed == "."
        || trimmed == ".."
        || trimmed.contains('/')
        || trimmed.contains('\\')
    {
        return Err(bad_request(
            "directory name must be one non-blank path segment",
        ));
    }
    let parent = std::path::Path::new(path);
    if !parent.is_absolute() {
        return Err(DshError::Other(format!(
            "directory-picker/unreadable: {path}"
        )));
    }
    let parent = parent
        .canonicalize()
        .map_err(|_| DshError::Other(format!("directory-picker/unreadable: {path}")))?;
    let target = parent.join(trimmed);
    if target.exists() {
        return Err(DshError::Other(format!(
            "directory-picker/exists: {}",
            target.display()
        )));
    }
    std::fs::create_dir(&target).map_err(|_| {
        DshError::Other(format!(
            "directory-picker/create-failed: {}",
            target.display()
        ))
    })?;
    Ok(Value::String(target.to_string_lossy().to_string()))
}

fn workspace_order(backend: &Backend) -> Vec<String> {
    backend
        .workspaces
        .load_doc()
        .pointer("/global/workspaceIds")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn workspace_mutate(
    backend: &Backend,
    mutate: impl FnOnce(&mut Value) -> Result<()>,
) -> Result<()> {
    let mut doc = backend.workspaces.load_doc();
    mutate(&mut doc)?;
    backend.workspaces.save_doc(&doc)?;
    backend.bus.send(dsh_core::BusEvent::WorkspaceChanged);
    Ok(())
}

fn workspace_view(backend: &Backend, id: &str) -> Option<Value> {
    backend
        .workspace_views()
        .into_iter()
        .find(|w| w.get("workspaceId").and_then(Value::as_str) == Some(id))
}

fn apply_path_op(target: &mut Value, path: &[&str], set: bool, value: Value) {
    let Some((head, tail)) = path.split_first() else {
        return;
    };
    if !target.is_object() {
        *target = json!({});
    }
    let Some(obj) = target.as_object_mut() else {
        return;
    };
    if tail.is_empty() {
        if set {
            obj.insert((*head).to_owned(), value);
        } else {
            obj.remove(*head);
        }
        return;
    }
    let child = obj.entry((*head).to_owned()).or_insert_with(|| json!({}));
    apply_path_op(child, tail, set, value);
}
