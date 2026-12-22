use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use dsh_core::{now_ms, DshError, Result};
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHeader {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: u32,
    pub id: String,
    #[serde(rename = "createdAt")]
    pub created_at: i64,
    pub cwd: String,
    #[serde(rename = "isSeeded", default)]
    pub is_seeded: bool,
    #[serde(rename = "delegationDepth", default)]
    pub delegation_depth: u32,
    #[serde(rename = "agentPreset", skip_serializing_if = "Option::is_none")]
    pub agent_preset: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl SessionHeader {
    pub fn new(cwd: impl Into<String>, agent_preset: Option<String>) -> Self {
        Self {
            kind: "session".into(),
            version: 4,
            id: format!("session-{}", uuid::Uuid::new_v4()),
            created_at: now_ms(),
            cwd: cwd.into(),
            is_seeded: false,
            delegation_depth: 0,
            agent_preset,
            extra: Map::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionLog {
    pub header: SessionHeader,
    pub events: Vec<Value>,
    pub path: PathBuf,
    pub compressed: bool,
}

impl SessionLog {
    pub fn title(&self) -> Option<String> {
        self.events.iter().rev().find_map(|e| {
            (e.get("type").and_then(Value::as_str) == Some("session/title"))
                .then(|| {
                    e.pointer("/data/title")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .flatten()
        })
    }

    pub fn model(&self) -> Option<Value> {
        self.events.iter().rev().find_map(|e| {
            (e.get("type").and_then(Value::as_str) == Some("model/selection"))
                .then(|| e.get("data").cloned())
                .flatten()
        })
    }

    pub fn updated_at(&self) -> i64 {
        self.events
            .iter()
            .rev()
            .find_map(|e| e.get("time").and_then(Value::as_i64))
            .unwrap_or(self.header.created_at)
    }

    pub fn next_seq(&self) -> i64 {
        self.events
            .iter()
            .filter_map(|e| e.get("seq").and_then(Value::as_i64))
            .max()
            .map(|s| s + 1)
            .unwrap_or(0)
    }

    pub fn last_seq(&self) -> Option<i64> {
        self.events
            .iter()
            .filter_map(|e| e.get("seq").and_then(Value::as_i64))
            .max()
    }

    pub fn is_blank(&self) -> bool {
        !self.events.iter().any(|e| {
            matches!(
                e.get("type").and_then(Value::as_str),
                Some("user/message" | "assistant/message" | "turn/start")
            )
        })
    }
}

#[derive(Debug, Clone)]
pub struct SessionMeta {
    pub header: SessionHeader,
    pub title: Option<String>,
    pub model: Option<Value>,
    pub updated_at: i64,
    pub event_count: usize,
    pub blank: bool,
}

#[derive(Debug, Clone, Default)]
pub struct EventOptions {
    pub surface_op: Option<String>,
    pub ignorable: bool,
    pub source_event_seqs: Option<Vec<i64>>,
}

type SessionLock = Arc<Mutex<()>>;

#[derive(Clone)]
pub struct SessionStore {
    root: PathBuf,
    cache: Arc<RwLock<HashMap<String, Arc<SessionLog>>>>,
    locks: Arc<Mutex<HashMap<String, SessionLock>>>,
}

impl SessionStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            cache: Arc::new(RwLock::new(HashMap::new())),
            locks: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn lock_for(&self, id: &str) -> SessionLock {
        let mut locks = self.locks.lock();
        locks
            .entry(id.to_owned())
            .or_insert_with(|| Arc::new(Mutex::new(())))
            .clone()
    }

    pub fn list(&self) -> Result<Vec<SessionMeta>> {
        let mut out = Vec::new();
        if !self.root.exists() {
            return Ok(out);
        }
        for project in std::fs::read_dir(&self.root)?.flatten() {
            if !project.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            for session in std::fs::read_dir(project.path())?.flatten() {
                if !session.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                let Some(file) = session_file(&session.path()) else {
                    continue;
                };
                let id = session.file_name().to_string_lossy().to_string();
                match self.load_from_file(&id, &file) {
                    Ok(log) => out.push(SessionMeta {
                        header: log.header.clone(),
                        title: log.title(),
                        model: log.model(),
                        updated_at: log.updated_at(),
                        event_count: log.events.len(),
                        blank: log.is_blank(),
                    }),
                    Err(err) => {
                        tracing::warn!(path = %file.display(), error = %err, "skipping unreadable session")
                    }
                }
            }
        }
        out.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        Ok(out)
    }

    pub fn find_dir(&self, id: &str) -> Result<PathBuf> {
        if id.is_empty()
            || id.contains('/')
            || id.contains('\\')
            || id.contains("..")
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(DshError::NotFound(format!("invalid session id {id:?}")));
        }
        if !self.root.exists() {
            return Err(DshError::NotFound(format!("session {id}")));
        }
        for project in std::fs::read_dir(&self.root)?.flatten() {
            if !project.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let dir = project.path().join(id);
            if dir.is_dir() && session_file(&dir).is_some() {
                return Ok(dir);
            }
        }
        Err(DshError::NotFound(format!("session {id}")))
    }

    pub fn load(&self, id: &str) -> Result<SessionLog> {
        if let Some(log) = self.cache.read().get(id) {
            return Ok((**log).clone());
        }
        let dir = self.find_dir(id)?;
        let file = session_file(&dir).ok_or_else(|| DshError::NotFound(format!("session {id}")))?;
        self.load_from_file(id, &file)
    }

    fn load_from_file(&self, id: &str, file: &Path) -> Result<SessionLog> {
        let (header, events, compressed) = read_log(file)?;
        let log = SessionLog {
            header,
            events,
            path: file.to_path_buf(),
            compressed,
        };
        self.cache
            .write()
            .insert(id.to_owned(), Arc::new(log.clone()));
        Ok(log)
    }

    pub fn create(&self, cwd: &Path, agent_preset: Option<String>) -> Result<SessionLog> {
        let header = SessionHeader::new(cwd.to_string_lossy(), agent_preset);
        let dir = self
            .root
            .join(dsh_core::DshPaths::project_dir_name(cwd))
            .join(&header.id);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("session.v4.jsonl.zstd");
        let header_line = serde_json::to_string(&header)?;
        write_frame(&path, &header_line, true)?;
        let log = SessionLog {
            header,
            events: Vec::new(),
            path,
            compressed: true,
        };
        self.cache
            .write()
            .insert(log.header.id.clone(), Arc::new(log.clone()));
        Ok(log)
    }

    pub fn append(
        &self,
        id: &str,
        event_type: &str,
        data: Value,
        opts: EventOptions,
    ) -> Result<Value> {
        let lock = self.lock_for(id);
        let _guard = lock.lock();
        let mut log = self.load(id)?;
        let seq = log.next_seq();
        let mut event = Map::new();
        event.insert("type".into(), Value::String(event_type.to_owned()));
        event.insert("seq".into(), json!(seq));
        event.insert("time".into(), json!(now_ms()));
        event.insert("data".into(), data);
        if let Some(op) = opts.surface_op {
            event.insert("surfaceOp".into(), Value::String(op));
        }
        if let Some(seqs) = opts.source_event_seqs {
            event.insert("sourceEventSeqs".into(), json!(seqs));
        }
        if opts.ignorable {
            event.insert("ignorable".into(), json!(true));
        }
        let event = Value::Object(event);
        let line = serde_json::to_string(&event)?;
        write_frame(&log.path, &line, log.compressed)?;
        log.events.push(event.clone());
        self.cache.write().insert(id.to_owned(), Arc::new(log));
        Ok(event)
    }

    /// Persist a whole log to a new file generation after validation; used by imports and tests.
    pub fn save_as(&self, log: &SessionLog, dir: &Path) -> Result<PathBuf> {
        std::fs::create_dir_all(dir)?;
        let path = dir.join("session.v4.jsonl.zstd");
        let mut bytes = encode_frame(&serde_json::to_string(&log.header)?, true)?;
        for event in &log.events {
            bytes.extend(encode_frame(&serde_json::to_string(event)?, true)?);
        }
        crate::write_atomic(&path, &bytes)?;
        Ok(path)
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let dir = self.find_dir(id)?;
        std::fs::remove_dir_all(&dir)?;
        self.cache.write().remove(id);
        Ok(())
    }

    pub fn fork(&self, id: &str, at_seq: Option<i64>) -> Result<SessionLog> {
        let source = self.load(id)?;
        let cwd = PathBuf::from(&source.header.cwd);
        let mut header = source.header.clone();
        header.id = format!("session-{}", uuid::Uuid::new_v4());
        header.created_at = now_ms();
        header.is_seeded = true;
        header.delegation_depth = 0;
        let events: Vec<Value> = match at_seq {
            Some(cut) => source
                .events
                .iter()
                .filter(|e| {
                    e.get("seq")
                        .and_then(Value::as_i64)
                        .map(|s| s <= cut)
                        .unwrap_or(false)
                })
                .cloned()
                .collect(),
            None => source.events.clone(),
        };
        let dir = self
            .root
            .join(dsh_core::DshPaths::project_dir_name(&cwd))
            .join(&header.id);
        let log = SessionLog {
            header,
            events,
            path: dir.join("session.v4.jsonl.zstd"),
            compressed: true,
        };
        let path = self.save_as(&log, &dir)?;
        let mut log = log;
        log.path = path;
        self.cache
            .write()
            .insert(log.header.id.clone(), Arc::new(log.clone()));
        Ok(log)
    }
}

fn session_file(dir: &Path) -> Option<PathBuf> {
    let re = regex::Regex::new(r"^session(?:\.v(\d+))?\.jsonl(\.zstd)?$").ok()?;
    let mut best: Option<(u32, bool, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(caps) = re.captures(&name) else {
            continue;
        };
        let version = caps
            .get(1)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .unwrap_or(0);
        let compressed = caps.get(2).is_some();
        let candidate = (version, compressed, entry.path());
        if best
            .as_ref()
            .map(|(bv, bc, _)| candidate.0 > *bv || (candidate.0 == *bv && candidate.1 && !*bc))
            .unwrap_or(true)
        {
            best = Some(candidate);
        }
    }
    best.map(|(_, _, p)| p)
}

fn read_log(path: &Path) -> Result<(SessionHeader, Vec<Value>, bool)> {
    let compressed = path.extension().and_then(|e| e.to_str()) == Some("zstd");
    let raw = if compressed {
        let mut file = File::open(path)?;
        let mut bytes = Vec::new();
        let mut decoder = zstd::stream::read::Decoder::new(&mut file)
            .map_err(|e| DshError::Storage(format!("open zstd {}: {e}", path.display())))?;
        decoder
            .read_to_end(&mut bytes)
            .map_err(|e| DshError::Storage(format!("decode {}: {e}", path.display())))?;
        bytes
    } else {
        std::fs::read(path)?
    };
    let text = String::from_utf8(raw)
        .map_err(|e| DshError::Storage(format!("non-UTF8 session {}: {e}", path.display())))?;
    let mut lines = text.lines().filter(|l| !l.trim().is_empty());
    let header_line = lines
        .next()
        .ok_or_else(|| DshError::Storage(format!("empty session log {}", path.display())))?;
    let header_value: Value = serde_json::from_str(header_line).map_err(|e| {
        DshError::Storage(format!("invalid session header {}: {e}", path.display()))
    })?;
    if header_value.get("type").and_then(Value::as_str) != Some("session") {
        return Err(DshError::Storage(format!(
            "session header missing in {}",
            path.display()
        )));
    }
    let version = header_value
        .get("version")
        .and_then(Value::as_u64)
        .unwrap_or(0) as u32;
    if version > 4 {
        return Err(DshError::Storage(format!(
            "session {} uses unsupported future version {version}",
            path.display()
        )));
    }
    let header: SessionHeader = serde_json::from_value(header_value).map_err(|e| {
        DshError::Storage(format!("invalid session header {}: {e}", path.display()))
    })?;
    let mut events = Vec::new();
    for (idx, line) in lines.enumerate() {
        match serde_json::from_str::<Value>(line) {
            Ok(v) if v.get("type").and_then(Value::as_str) == Some("session") => {}
            Ok(v) => events.push(v),
            Err(err) => {
                // Torn final line from a crash is recoverable; committed mid-log damage is not.
                tracing::warn!(path = %path.display(), line = idx + 2, error = %err, "ignoring malformed session tail");
                break;
            }
        }
    }
    Ok((header, events, compressed))
}

fn encode_frame(line: &str, checksum: bool) -> Result<Vec<u8>> {
    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 3)
        .map_err(|e| DshError::Storage(format!("zstd encoder: {e}")))?;
    encoder
        .include_checksum(checksum)
        .map_err(|e| DshError::Storage(format!("zstd checksum: {e}")))?;
    encoder.write_all(line.as_bytes())?;
    encoder.write_all(b"\n")?;
    encoder
        .finish()
        .map_err(|e| DshError::Storage(format!("zstd finish: {e}")))
}

fn write_frame(path: &Path, line: &str, compressed: bool) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if compressed {
        let frame = encode_frame(line, true)?;
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(&frame)?;
        file.sync_all()?;
    } else {
        let mut file = OpenOptions::new().create(true).append(true).open(path)?;
        file.write_all(line.as_bytes())?;
        file.write_all(b"\n")?;
        file.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_append_reload_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let cwd = dir.path().join("project");
        std::fs::create_dir_all(&cwd).unwrap();
        let log = store.create(&cwd, Some("standard".into())).unwrap();
        store
            .append(
                &log.header.id,
                "user/message",
                json!({"content":[{"type":"text","text":"hi"}]}),
                EventOptions::default(),
            )
            .unwrap();
        let reloaded = SessionStore::new(dir.path()).load(&log.header.id).unwrap();
        assert_eq!(reloaded.events.len(), 1);
        assert_eq!(reloaded.events[0]["seq"], 0);
        assert_eq!(reloaded.header.agent_preset.as_deref(), Some("standard"));
        let list = SessionStore::new(dir.path()).list().unwrap();
        assert_eq!(list.len(), 1);
    }
}
