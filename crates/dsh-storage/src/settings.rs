use std::path::PathBuf;

use dsh_core::{AppConfig, DshPaths, Pricing, ProviderConfig, Result, ToolPolicy};
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::CredentialsStore;

#[derive(Clone)]
pub struct SettingsStore {
    paths: DshPaths,
    credentials: CredentialsStore,
    lock: std::sync::Arc<Mutex<()>>,
}

impl SettingsStore {
    pub fn new(paths: DshPaths, credentials: CredentialsStore) -> Self {
        Self {
            paths,
            credentials,
            lock: std::sync::Arc::new(Mutex::new(())),
        }
    }

    pub fn file(&self) -> PathBuf {
        self.paths.storages().join("settings.json")
    }

    pub fn load(&self) -> Value {
        let _guard = self.lock.lock();
        self.load_unlocked()
    }

    fn load_unlocked(&self) -> Value {
        let mut base = json!({
            "provider": "deepseek-official",
            "baseUrl": "https://api.deepseek.com/anthropic",
            "apiKeyEnv": "DEEPSEEK_API_KEY",
            "model": "deepseek-flash",
            "reasoningEffort": "high",
            "maxTokens": 256000,
            "contextWindow": 1048576,
            "permissionMode": "workspace-write",
            "approvalPolicy": "ask",
            "theme": "system",
            "locale": "en",
            "tools": {
                "maxOutputBytes": 1000000,
                "maxReadLines": 2000,
                "commandTimeoutSecs": 120,
                "allowNetwork": true
            },
            "pricing": {
                "inputPerMillion": 0.28,
                "cacheReadPerMillion": 0.028,
                "cacheWritePerMillion": 0.28,
                "outputPerMillion": 0.42
            }
        });
        if let Ok(text) = std::fs::read_to_string(self.file()) {
            if let Ok(stored) = serde_json::from_str::<Value>(&text) {
                merge(&mut base, stored);
            }
        }
        base
    }

    pub fn update(&self, patch: &Value) -> Result<Value> {
        let _guard = self.lock.lock();
        let mut current = self.load_unlocked();
        merge(&mut current, patch.clone());
        let bytes = serde_json::to_vec_pretty(&current)?;
        crate::write_atomic(&self.file(), &bytes)?;
        Ok(current)
    }

    pub fn replace(&self, value: Value) -> Result<Value> {
        let _guard = self.lock.lock();
        let bytes = serde_json::to_vec_pretty(&value)?;
        crate::write_atomic(&self.file(), &bytes)?;
        Ok(value)
    }

    /// Compose effective Rust runtime configuration from env, settings.json and the upstream profile patch.
    pub fn app_config(&self, profile: &str) -> AppConfig {
        let settings = self.load();
        let mut provider = ProviderConfig::default();
        provider.api_key_env = settings
            .get("apiKeyEnv")
            .and_then(Value::as_str)
            .unwrap_or(&provider.api_key_env)
            .to_owned();
        provider.base_url = settings
            .get("baseUrl")
            .and_then(Value::as_str)
            .unwrap_or(&provider.base_url)
            .to_owned();
        provider.model = settings
            .get("model")
            .and_then(Value::as_str)
            .unwrap_or(&provider.model)
            .to_owned();
        provider.reasoning_effort = settings
            .get("reasoningEffort")
            .and_then(Value::as_str)
            .unwrap_or(&provider.reasoning_effort)
            .to_owned();
        if let Some(n) = settings.get("maxTokens").and_then(Value::as_u64) {
            provider.max_tokens = n as u32;
        }
        if let Some(n) = settings.get("contextWindow").and_then(Value::as_u64) {
            provider.context_window = n;
        }
        if let Some(p) = settings.get("pricing") {
            let get =
                |name: &str, default: f64| p.get(name).and_then(Value::as_f64).unwrap_or(default);
            provider.pricing = Pricing {
                input_per_million: get("inputPerMillion", provider.pricing.input_per_million),
                cache_read_per_million: get(
                    "cacheReadPerMillion",
                    provider.pricing.cache_read_per_million,
                ),
                cache_write_per_million: get(
                    "cacheWritePerMillion",
                    provider.pricing.cache_write_per_million,
                ),
                output_per_million: get("outputPerMillion", provider.pricing.output_per_million),
            };
        }
        if let Ok(base) = std::env::var("DEEPSEEK_BASE_URL") {
            if !base.trim().is_empty() {
                provider.base_url = base;
            }
        }
        if let Ok(model) = std::env::var("DEEPSEEK_MODEL") {
            if !model.trim().is_empty() {
                provider.model = model;
            }
        }
        if let Ok(effort) = std::env::var("DEEPSEEK_REASONING_EFFORT") {
            if !effort.trim().is_empty() {
                provider.reasoning_effort = effort;
            }
        }

        // Read the upstream profile patch without modifying it. Unknown fields are ignored.
        let patch_path = self.paths.profile_dir(profile).join("cordis.patch.yml");
        if let Ok(text) = std::fs::read_to_string(&patch_path) {
            if let Ok(serde_yaml::Value::Sequence(rows)) =
                serde_yaml::from_str::<serde_yaml::Value>(&text)
            {
                for row in rows {
                    let Some(id) = row.get("id").and_then(|v| v.as_str()) else {
                        continue;
                    };
                    let Some(config) = row.get("config") else {
                        continue;
                    };
                    match id {
                        "agent-default-model" => {
                            if let Some(model) = config.get("model").and_then(|v| v.as_str()) {
                                provider.model = model.to_owned();
                            }
                            if let Some(effort) =
                                config.get("reasoningEffort").and_then(|v| v.as_str())
                            {
                                provider.reasoning_effort = effort.to_owned();
                            }
                        }
                        "llm-deepseek-api-key" => {
                            if let Some(base) = config.get("baseURL").and_then(|v| v.as_str()) {
                                if std::env::var("DEEPSEEK_BASE_URL")
                                    .map(|v| v.trim().is_empty())
                                    .unwrap_or(true)
                                {
                                    provider.base_url = base.to_owned();
                                }
                            }
                            if let Some(env_name) = config.get("apiKeyEnv").and_then(|v| v.as_str())
                            {
                                provider.api_key_env = env_name.to_owned();
                            }
                            if let Some(n) = config.get("maxTokens").and_then(|v| v.as_u64()) {
                                provider.max_tokens = n as u32;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        provider.api_key = self.credentials.resolve(&provider.api_key_env);

        let mut tools = ToolPolicy::default();
        if let Some(mode) = settings.get("permissionMode").and_then(Value::as_str) {
            tools.mode = match mode {
                "read-only" => dsh_core::PermissionMode::ReadOnly,
                "danger-full-access" => dsh_core::PermissionMode::DangerFullAccess,
                _ => dsh_core::PermissionMode::WorkspaceWrite,
            };
        }
        if let Some(policy) = settings.get("approvalPolicy").and_then(Value::as_str) {
            tools.approval_policy = policy.to_owned();
        }
        if let Some(t) = settings.get("tools") {
            if let Some(n) = t.get("maxOutputBytes").and_then(Value::as_u64) {
                tools.max_output_bytes = n as usize;
            }
            if let Some(n) = t.get("maxReadLines").and_then(Value::as_u64) {
                tools.max_read_lines = n as usize;
            }
            if let Some(n) = t.get("commandTimeoutSecs").and_then(Value::as_u64) {
                tools.command_timeout_secs = n;
            }
            if let Some(v) = t.get("allowNetwork").and_then(Value::as_bool) {
                tools.allow_network = v;
            }
        }
        AppConfig {
            max_context_tokens: provider.context_window,
            provider,
            tools,
            data_dir: self.paths.home().to_path_buf(),
            profile: profile.to_owned(),
            ..AppConfig::default()
        }
    }
}

fn merge(target: &mut Value, patch: Value) {
    match (target, patch) {
        (Value::Object(t), Value::Object(p)) => {
            for (k, v) in p {
                match t.get_mut(&k) {
                    Some(existing) => merge(existing, v),
                    None => {
                        t.insert(k, v);
                    }
                }
            }
        }
        (target, patch) => *target = patch,
    }
}
