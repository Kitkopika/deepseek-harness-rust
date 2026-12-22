use std::path::PathBuf;

use dsh_core::{DshError, Result};
use parking_lot::Mutex;
use serde_json::{json, Value};

/// Upstream-compatible `.credentials.yaml` reader/writer. Values never enter logs or wire DTOs.
#[derive(Clone)]
pub struct CredentialsStore {
    path: PathBuf,
    lock: std::sync::Arc<Mutex<()>>,
}

impl CredentialsStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            lock: std::sync::Arc::new(Mutex::new(())),
        }
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    fn load_yaml(&self) -> Result<serde_yaml::Value> {
        if !self.path.exists() {
            return Ok(serde_yaml::Value::Mapping(Default::default()));
        }
        let text = std::fs::read_to_string(&self.path)?;
        if text.trim().is_empty() {
            return Ok(serde_yaml::Value::Mapping(Default::default()));
        }
        serde_yaml::from_str(&text)
            .map_err(|e| DshError::Storage(format!("invalid credentials file: {e}")))
    }

    fn save_yaml(&self, value: &serde_yaml::Value) -> Result<()> {
        let text = serde_yaml::to_string(value)
            .map_err(|e| DshError::Storage(format!("encode credentials: {e}")))?;
        crate::write_atomic(&self.path, text.as_bytes())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    /// Resolve a credential reference: stored refs first, then the process environment.
    pub fn resolve(&self, reference: &str) -> Option<String> {
        let _guard = self.lock.lock();
        if let Ok(doc) = self.load_yaml() {
            if let Some(refs) = doc.get("refs").and_then(|v| v.as_mapping()) {
                if let Some(value) = refs.get(serde_yaml::Value::String(reference.to_owned())) {
                    let text = match value {
                        serde_yaml::Value::String(s) => Some(s.clone()),
                        serde_yaml::Value::Mapping(map) => map
                            .get(serde_yaml::Value::String("value".into()))
                            .and_then(|v| v.as_str())
                            .map(str::to_owned),
                        _ => None,
                    };
                    if let Some(text) = text {
                        if !text.trim().is_empty() {
                            return Some(text.trim().to_owned());
                        }
                    }
                }
            }
        }
        std::env::var(reference)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    }

    pub fn set(&self, reference: &str, value: &str) -> Result<()> {
        let _guard = self.lock.lock();
        let mut doc = self.load_yaml()?;
        if !doc.is_mapping() {
            doc = serde_yaml::Value::Mapping(Default::default());
        }
        let root = doc.as_mapping_mut().expect("mapping");
        if !root.contains_key(serde_yaml::Value::String("version".into())) {
            root.insert("version".into(), serde_yaml::Value::Number(1.into()));
        }
        let refs_key = serde_yaml::Value::String("refs".into());
        if !root.get(&refs_key).map(|v| v.is_mapping()).unwrap_or(false) {
            root.insert(
                refs_key.clone(),
                serde_yaml::Value::Mapping(Default::default()),
            );
        }
        root.get_mut(&refs_key)
            .and_then(|v| v.as_mapping_mut())
            .expect("refs mapping")
            .insert(
                serde_yaml::Value::String(reference.to_owned()),
                serde_yaml::Value::String(value.trim().to_owned()),
            );
        self.save_yaml(&doc)
    }

    pub fn unset(&self, reference: &str) -> Result<()> {
        let _guard = self.lock.lock();
        let mut doc = self.load_yaml()?;
        if let Some(refs) = doc.get_mut("refs").and_then(|v| v.as_mapping_mut()) {
            refs.remove(serde_yaml::Value::String(reference.to_owned()));
            self.save_yaml(&doc)?;
        }
        Ok(())
    }

    pub fn describe(&self, reference: &str) -> Value {
        let stored = {
            let _guard = self.lock.lock();
            self.load_yaml()
                .ok()
                .and_then(|doc| {
                    doc.get("refs").and_then(|v| v.as_mapping()).and_then(|m| {
                        m.get(serde_yaml::Value::String(reference.to_owned()))
                            .cloned()
                    })
                })
                .is_some()
        };
        let env_set = std::env::var(reference)
            .map(|v| !v.trim().is_empty())
            .unwrap_or(false);
        let configured = stored || env_set;
        json!({
            "configured": configured,
            "source": if stored { Some("store") } else if env_set { Some("env") } else { None },
            "writable": true,
            "masked": if stored { Some("••••••••") } else { None },
        })
    }

    pub fn list_records(&self) -> Vec<Value> {
        let _guard = self.lock.lock();
        let Ok(doc) = self.load_yaml() else {
            return Vec::new();
        };
        let Some(records) = doc.get("records").and_then(|v| v.as_mapping()) else {
            return Vec::new();
        };
        records
            .iter()
            .map(|(k, v)| {
                let key = k.as_str().unwrap_or_default().to_owned();
                let kind = v.get("kind").and_then(|x| x.as_str()).map(str::to_owned);
                json!({"key": key, "kind": kind})
            })
            .collect()
    }
}
