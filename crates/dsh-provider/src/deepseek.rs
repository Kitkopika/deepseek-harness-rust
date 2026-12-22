//! Native DeepSeek Messages API adapter. Filled in by the provider module.

use async_trait::async_trait;
use dsh_core::{DshError, LlmRequest, ProviderConfig, Result, StreamEvent};
use futures_util::stream::BoxStream;

use crate::LanguageModel;

#[derive(Debug, thiserror::Error)]
pub enum ProviderError {
    #[error("{0}")]
    Other(String),
}

#[derive(Clone)]
pub struct DeepSeekProvider {
    config: ProviderConfig,
    client: reqwest::Client,
}

impl DeepSeekProvider {
    pub fn new(config: ProviderConfig) -> Result<Self> {
        let client = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(20))
            .pool_idle_timeout(std::time::Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| DshError::Config(format!("build HTTP client: {e}")))?;
        Ok(Self { config, client })
    }

    pub fn config(&self) -> &ProviderConfig {
        &self.config
    }
}

#[async_trait]
impl LanguageModel for DeepSeekProvider {
    async fn stream(&self, _request: LlmRequest) -> Result<BoxStream<'static, Result<StreamEvent>>> {
        Err(DshError::Provider { code: "NOT_IMPLEMENTED".into(), message: "provider not initialized".into() })
    }
    fn model(&self) -> &str {
        &self.config.model
    }
}
