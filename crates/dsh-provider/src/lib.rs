//! Language-model provider adapters. The native DeepSeek Messages/SSE adapter lives here.

pub mod deepseek;
pub mod sse;
mod translate;
mod wire;

pub use deepseek::{DeepSeekProvider, ProviderError};
pub use sse::{SseDecoder, SseEvent};

use async_trait::async_trait;
use dsh_core::{LlmRequest, Result, StreamEvent};
use futures_util::stream::BoxStream;

#[async_trait]
pub trait LanguageModel: Send + Sync {
    async fn stream(&self, request: LlmRequest) -> Result<BoxStream<'static, Result<StreamEvent>>>;
    fn model(&self) -> &str;
}
