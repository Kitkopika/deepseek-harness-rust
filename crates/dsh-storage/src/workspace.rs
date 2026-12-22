use std::path::PathBuf;

use chrono::Utc;
use dsh_core::{now_ms, DshError, Result};
use parking_lot::Mutex;
use serde_json::{json, Value};

#[derive(Clone)]
pub struct WorkspaceStore {
    file: PathBuf,
    lock: std::sync::Arc<Mutex<()>>,
}

impl WorkspaceStore {
    pub fn new(file: impl Into<PathBuf>) -> Self {
        Self {
            file: file.into(),
            lock: std::sync::Arc::new(Mutex::new(())),
        }
    }

    pub fn load_doc(&self) -> Value {
        let _guard = self.lock.lock();
        self.load_unlocked()
    }

    pub fn save_doc(&self, doc: &Value) -> Result<()> {
        let _guard = self.lock.lock();
        self.save_unlocked(doc)
    }

    fn load_unlocked(&self) -> Value {
        let mut doc = json!({
            "unit": {"name": "workspace", "version": 2},
            "global": {
                "initialized": false,
                "defaultWorkspaceId": null,
                "workspaceIds": [],
                "archivedSessionIds": [],
                "pinnedSessionIds": []
            },
            "tables": {"workspaces": {}}
        });
        if let Ok(text) = std::fs::read_to_string(&self.file) {
            if let Ok(stored) = serde_json::from_str::<Value>(&text) {
                if stored.get("tables").is_some() {
                    doc = stored;
                }
            }
        }
        doc
    }

    fn save_unlocked(&self, doc: &Value) -> Result<()> {
        crate::write_atomic(&self.file, &serde_json::to_vec_pretty(doc)?)?;
        Ok(())
    }

    pub fn ensure_default(&self, default_path: &PathBuf) -> Result<String> {
        let _guard = self.lock.lock();
        let mut doc = self.load_unlocked();
        let existing = doc
            .pointer("/global/defaultWorkspaceId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(id) = existing {
            if doc.pointer(&format!("/tables/workspaces/{id}")).is_some() {
                return Ok(id);
            }
        }
        let id = uuid::Uuid::new_v4().to_string();
        let now = Utc::now();
        std::fs::create_dir_all(default_path)?;
        let title = default_path
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "default-workspace".into());
        let row = json!({
            "path": default_path.to_string_lossy(),
            "title": title,
            "sessionIds": [],
            "createdAt": now.to_rfc3339(),
            "updatedAt": now.to_rfc3339()
        });
        let root = doc
            .as_object_mut()
            .ok_or_else(|| DshError::Storage("workspace document is not an object".into()))?;
        let global = root
            .entry("global")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| DshError::Storage("workspace.global is not an object".into()))?;
        global.insert("initialized".into(), json!(true));
        global.insert("defaultWorkspaceId".into(), json!(id));
        if let Some(ids) = global.get_mut("workspaceIds").and_then(Value::as_array_mut) {
            ids.push(json!(id));
        } else {
            global.insert("workspaceIds".into(), json!([id]));
        }
        let tables = root
            .entry("tables")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| DshError::Storage("workspace.tables is not an object".into()))?;
        let workspaces = tables
            .entry("workspaces")
            .or_insert_with(|| json!({}))
            .as_object_mut()
            .ok_or_else(|| {
                DshError::Storage("workspace.tables.workspaces is not an object".into())
            })?;
        workspaces.insert(id.clone(), row);
        self.save_unlocked(&doc)?;
        Ok(id)
    }

    pub fn attach_session(&self, session_id: &str, cwd: &str) -> Result<()> {
        let _guard = self.lock.lock();
        let mut doc = self.load_unlocked();
        let default_id = doc
            .pointer("/global/defaultWorkspaceId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let Some(workspaces) = doc
            .pointer_mut("/tables/workspaces")
            .and_then(Value::as_object_mut)
        else {
            return Ok(());
        };
        let mut target: Option<String> = workspaces
            .iter()
            .find(|(_, row)| {
                row.get("path")
                    .and_then(Value::as_str)
                    .map(|p| normalize_path(p) == normalize_path(cwd))
                    .unwrap_or(false)
            })
            .map(|(id, _)| id.clone());
        if target.is_none() {
            target = default_id.filter(|id| workspaces.contains_key(id));
        }
        let Some(target) = target else { return Ok(()) };
        let row = workspaces.get_mut(&target).expect("target exists");
        if let Some(ids) = row.get_mut("sessionIds").and_then(Value::as_array_mut) {
            ids.retain(|v| v.as_str() != Some(session_id));
            ids.insert(0, json!(session_id));
        } else {
            row["sessionIds"] = json!([session_id]);
        }
        row["updatedAt"] = json!(Utc::now().to_rfc3339());
        self.save_unlocked(&doc)
    }

    pub fn attach_session_to(&self, workspace_id: &str, session_id: &str) -> Result<()> {
        let _guard = self.lock.lock();
        let mut doc = self.load_unlocked();
        let Some(workspaces) = doc
            .pointer_mut("/tables/workspaces")
            .and_then(Value::as_object_mut)
        else {
            return Ok(());
        };
        let Some(row) = workspaces.get_mut(workspace_id) else {
            return Ok(());
        };
        if let Some(ids) = row.get_mut("sessionIds").and_then(Value::as_array_mut) {
            ids.retain(|v| v.as_str() != Some(session_id));
            ids.insert(0, json!(session_id));
        } else {
            row["sessionIds"] = json!([session_id]);
        }
        row["updatedAt"] = json!(Utc::now().to_rfc3339());
        self.save_unlocked(&doc)
    }

    pub fn path_of(&self, workspace_id: &str) -> Option<String> {
        let doc = self.load_doc();
        doc.pointer(&format!("/tables/workspaces/{workspace_id}/path"))
            .and_then(Value::as_str)
            .map(str::to_owned)
    }

    pub fn create(&self, path: &str, title: Option<&str>) -> Result<Value> {
        let _guard = self.lock.lock();
        let mut doc = self.load_unlocked();
        let id = uuid::Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        let path_buf = PathBuf::from(path);
        std::fs::create_dir_all(&path_buf)?;
        let title = title
            .map(str::to_owned)
            .or_else(|| {
                path_buf
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
            })
            .unwrap_or_else(|| "workspace".into());
        let row = json!({
            "path": path,
            "title": title,
            "sessionIds": [],
            "createdAt": now,
            "updatedAt": now
        });
        let global = doc
            .pointer_mut("/global")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| DshError::Storage("missing workspace global".into()))?;
        global
            .entry("workspaceIds")
            .or_insert_with(|| json!([]))
            .as_array_mut()
            .ok_or_else(|| DshError::Storage("workspaceIds not array".into()))?
            .insert(0, json!(id));
        doc.pointer_mut("/tables/workspaces")
            .and_then(Value::as_object_mut)
            .ok_or_else(|| DshError::Storage("missing workspaces table".into()))?
            .insert(id.clone(), row);
        self.save_unlocked(&doc)?;
        Ok(json!({"workspaceId": id, "title": title, "path": path}))
    }

    pub fn set_archived(&self, session_id: &str, archived: bool) -> Result<()> {
        let _guard = self.lock.lock();
        let mut doc = self.load_unlocked();
        let ids = doc
            .pointer_mut("/global/archivedSessionIds")
            .and_then(Value::as_array_mut);
        if let Some(ids) = ids {
            ids.retain(|v| v.as_str() != Some(session_id));
            if archived {
                ids.push(json!(session_id));
            }
        }
        self.save_unlocked(&doc)
    }

    pub fn updated_at_ms(&self) -> i64 {
        std::fs::metadata(&self.file)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as i64)
            .unwrap_or_else(now_ms)
    }
}

fn normalize_path(path: &str) -> String {
    path.replace('\\', "/").trim_end_matches('/').to_lowercase()
}
