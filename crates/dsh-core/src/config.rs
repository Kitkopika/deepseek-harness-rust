use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use crate::types::Pricing;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "kebab-case")]
pub enum PermissionMode {
    ReadOnly,
    #[default]
    WorkspaceWrite,
    DangerFullAccess,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolPolicy {
    pub mode: PermissionMode,
    pub approval_policy: String,
    pub max_output_bytes: usize,
    pub max_read_lines: usize,
    pub command_timeout_secs: u64,
    pub allow_network: bool,
}

impl Default for ToolPolicy {
    fn default() -> Self {
        Self {
            mode: PermissionMode::WorkspaceWrite,
            approval_policy: "ask".into(),
            max_output_bytes: 1_000_000,
            max_read_lines: 2000,
            command_timeout_secs: 120,
            allow_network: true,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderConfig {
    pub name: String,
    pub base_url: String,
    pub api_key_env: String,
    #[serde(default)]
    pub api_key: Option<String>,
    pub model: String,
    pub reasoning_effort: String,
    pub max_tokens: u32,
    pub context_window: u64,
    pub stream_idle_timeout_secs: u64,
    pub max_retries: u32,
    pub pricing: Pricing,
    #[serde(default)]
    pub models: Vec<String>,
}

impl Default for ProviderConfig {
    fn default() -> Self {
        Self {
            name: "deepseek-official".into(),
            base_url: "https://api.deepseek.com/anthropic".into(),
            api_key_env: "DEEPSEEK_API_KEY".into(),
            api_key: None,
            model: "deepseek-flash".into(),
            reasoning_effort: "high".into(),
            max_tokens: 256_000,
            context_window: 1_048_576,
            stream_idle_timeout_secs: 300,
            max_retries: 3,
            pricing: Pricing {
                input_per_million: 0.28,
                cache_read_per_million: 0.028,
                cache_write_per_million: 0.28,
                output_per_million: 0.42,
            },
            models: vec!["deepseek-flash".into(), "deepseek-v4-pro".into()],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub provider: ProviderConfig,
    pub tools: ToolPolicy,
    pub system_prompt: String,
    pub max_steps_per_turn: u32,
    pub max_context_tokens: u64,
    pub compaction_threshold: f64,
    pub data_dir: PathBuf,
    pub profile: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            provider: ProviderConfig::default(),
            tools: ToolPolicy::default(),
            system_prompt: "You are a coding agent powered by DeepSeek Harness.".into(),
            max_steps_per_turn: 64,
            max_context_tokens: 1_000_000,
            compaction_threshold: 0.8,
            data_dir: PathBuf::new(),
            profile: "desktop".into(),
        }
    }
}
