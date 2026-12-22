//! Native DeepSeek Messages API adapter (`POST {base}/v1/messages`).

use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use dsh_core::{DshError, LlmRequest, ProviderConfig, Result, StreamEvent};
use futures_util::stream::{self, BoxStream, StreamExt};
use rand::Rng;
use reqwest::header::{HeaderMap, HeaderValue, ACCEPT, CONTENT_TYPE, RETRY_AFTER};
use reqwest::Response;
use serde_json::Value;

use crate::sse::SseDecoder;
use crate::translate::{self, StreamTranslator};
use crate::wire;
use crate::LanguageModel;

const ANTHROPIC_VERSION: &str = "2023-06-01";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const RETRY_BASE_DELAY_MS: u64 = 500;
const RETRY_MAX_DELAY_MS: u64 = 8_000;

/// Structured provider failure; `DshError::Provider` carries the same code and message.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct ProviderError {
    pub code: String,
    pub message: String,
}

impl ProviderError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
        }
    }
}

impl From<ProviderError> for DshError {
    fn from(error: ProviderError) -> Self {
        DshError::Provider {
            code: error.code,
            message: error.message,
        }
    }
}

pub(crate) fn provider_error(code: impl Into<String>, message: impl Into<String>) -> DshError {
    ProviderError::new(code, message).into()
}

/// DeepSeek Messages adapter with a pooled HTTP client and no redirect following.
#[derive(Clone)]
pub struct DeepSeekProvider {
    config: ProviderConfig,
    client: reqwest::Client,
    api_root: String,
}

impl DeepSeekProvider {
    /// Validate the endpoint and build the HTTP client. A missing API key is reported by `stream`.
    pub fn new(config: ProviderConfig) -> Result<Self> {
        let api_root = wire::api_root(&config.base_url)?;
        let client = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_idle_timeout(Duration::from_secs(90))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|error| DshError::Config(format!("build HTTP client: {error}")))?;
        Ok(Self {
            config,
            client,
            api_root,
        })
    }

    pub fn config(&self) -> &ProviderConfig {
        &self.config
    }

    /// List model ids from `GET {api-root}/models?limit=1000`.
    pub async fn list_models(&self) -> Result<Vec<String>> {
        let auth = self.auth_headers()?;
        let idle = self.idle_timeout();
        let url = format!("{}?limit=1000", wire::models_url(&self.api_root));
        let response = tokio::time::timeout(
            idle,
            self.client
                .get(&url)
                .headers(auth)
                .header(ACCEPT, "application/json")
                .send(),
        )
        .await
        .map_err(|_| provider_error("TIMEOUT", "DeepSeek Messages model listing timed out"))?
        .map_err(|error| transport_error("DeepSeek Messages model listing failed", &error))?;
        let status = response.status();
        let bytes = read_body(response, idle).await?;
        if !status.is_success() {
            let raw: Option<Value> = serde_json::from_slice(&bytes).ok();
            return Err(wire::classify_provider_error(
                Some(status.as_u16()),
                raw.as_ref(),
            ));
        }
        let raw: Value = serde_json::from_slice(&bytes).map_err(|_| {
            provider_error(
                "MALFORMED_RESPONSE",
                "DeepSeek Messages model listing returned invalid JSON",
            )
        })?;
        let data = raw.get("data").and_then(Value::as_array).ok_or_else(|| {
            provider_error(
                "MALFORMED_RESPONSE",
                "DeepSeek Messages model listing is missing data",
            )
        })?;
        let mut models = Vec::new();
        let mut seen = std::collections::HashSet::new();
        for entry in data {
            if let Some(id) = entry
                .get("id")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            {
                if seen.insert(id.to_owned()) {
                    models.push(id.to_owned());
                }
            }
        }
        Ok(models)
    }

    async fn send_with_retry(
        &self,
        url: &str,
        auth: &HeaderMap,
        body: &Value,
        stream_response: bool,
        idle: Duration,
    ) -> Result<Response> {
        let payload = serde_json::to_vec(body)?;
        let accept = if stream_response {
            "text/event-stream"
        } else {
            "application/json"
        };
        let mut retry = 0u32;
        loop {
            tracing::debug!(url, attempt = retry + 1, "DeepSeek Messages request");
            let builder = self
                .client
                .post(url)
                .headers(auth.clone())
                .header(CONTENT_TYPE, "application/json")
                .header(ACCEPT, accept)
                .body(payload.clone());
            let mut retry_after: Option<Duration> = None;
            let (error, retryable): (DshError, bool) =
                match tokio::time::timeout(idle, builder.send()).await {
                    Err(_) => (
                        provider_error(
                            "TIMEOUT",
                            "DeepSeek Messages request timed out before response headers",
                        ),
                        true,
                    ),
                    Ok(Err(error)) => {
                        let retryable = error.is_timeout() || error.is_connect();
                        (
                            transport_error("DeepSeek Messages transport failed", &error),
                            retryable,
                        )
                    }
                    Ok(Ok(response)) => {
                        let status = response.status();
                        if status.is_success() {
                            return Ok(response);
                        }
                        retry_after = parse_retry_after(response.headers());
                        let text = match tokio::time::timeout(idle, response.text()).await {
                            Ok(Ok(text)) => text,
                            _ => String::new(),
                        };
                        let raw: Option<Value> = serde_json::from_str(&text).ok();
                        let classified =
                            wire::classify_provider_error(Some(status.as_u16()), raw.as_ref());
                        let retryable = matches!(
                            &classified,
                            DshError::Provider { code, .. }
                                if code == "RATE_LIMIT" || code == "SERVER"
                        );
                        (classified, retryable)
                    }
                };
            if retryable && retry < self.config.max_retries {
                retry += 1;
                let delay = retry_after.unwrap_or_else(|| backoff_delay(retry));
                let code = match &error {
                    DshError::Provider { code, .. } => code.as_str(),
                    _ => "TRANSPORT",
                };
                tracing::debug!(
                    retry,
                    delay_ms = delay.as_millis() as u64,
                    code,
                    "DeepSeek Messages retrying"
                );
                tokio::time::sleep(delay).await;
                continue;
            }
            return Err(error);
        }
    }

    fn idle_timeout(&self) -> Duration {
        Duration::from_secs(self.config.stream_idle_timeout_secs.max(1))
    }

    fn auth_headers(&self) -> Result<HeaderMap> {
        let key = self
            .config
            .api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or_else(|| {
                provider_error(
                    "MISSING_CREDENTIAL",
                    format!(
                        "DeepSeek: no API key configured for provider \"{}\"",
                        self.config.name
                    ),
                )
            })?;
        let mut value = HeaderValue::from_str(key).map_err(|_| {
            provider_error(
                "INVALID_CREDENTIAL",
                format!(
                    "DeepSeek: API key for provider \"{}\" is not a valid HTTP header value",
                    self.config.name
                ),
            )
        })?;
        value.set_sensitive(true);
        let mut headers = HeaderMap::new();
        headers.insert("x-api-key", value);
        headers.insert(
            "anthropic-version",
            HeaderValue::from_static(ANTHROPIC_VERSION),
        );
        Ok(headers)
    }
}

#[async_trait]
impl LanguageModel for DeepSeekProvider {
    async fn stream(&self, request: LlmRequest) -> Result<BoxStream<'static, Result<StreamEvent>>> {
        // Missing or invalid credentials fail before any network I/O.
        let auth = self.auth_headers()?;
        let body = wire::build_request_body(&self.config, &request)?;
        let idle = self.idle_timeout();
        let url = wire::messages_url(&self.api_root);
        let response = self
            .send_with_retry(&url, &auth, &body, request.stream, idle)
            .await?;
        if request.stream {
            Ok(stream_sse(response, idle))
        } else {
            let bytes = read_body(response, idle).await?;
            let raw: Value = serde_json::from_slice(&bytes).map_err(|_| {
                provider_error(
                    "MALFORMED_RESPONSE",
                    "DeepSeek Messages returned invalid JSON",
                )
            })?;
            let events = translate::translate_message(&raw)?;
            let stream: BoxStream<'static, Result<StreamEvent>> =
                stream::iter(events.into_iter().map(Ok::<_, DshError>)).boxed();
            Ok(stream)
        }
    }

    fn model(&self) -> &str {
        &self.config.model
    }
}

fn transport_error(context: &str, error: &reqwest::Error) -> DshError {
    let code = if error.is_timeout() {
        "TIMEOUT"
    } else {
        "TRANSPORT"
    };
    provider_error(code, format!("{context}: {error}"))
}

async fn read_body(response: Response, idle: Duration) -> Result<Bytes> {
    match tokio::time::timeout(idle, response.bytes()).await {
        Err(_) => Err(provider_error(
            "TIMEOUT",
            "DeepSeek Messages response timed out",
        )),
        Ok(Err(error)) => Err(transport_error(
            "DeepSeek Messages response body read failed",
            &error,
        )),
        Ok(Ok(bytes)) => Ok(bytes),
    }
}

/// Delay before retry number `retry` (1-based): exponential from 500ms, capped at 8s, 50-100% jitter.
fn backoff_delay(retry: u32) -> Duration {
    let exponent = retry.saturating_sub(1).min(16);
    let base = RETRY_BASE_DELAY_MS.saturating_mul(1u64 << exponent);
    let ms = base.min(RETRY_MAX_DELAY_MS);
    let jitter = rand::thread_rng().gen_range(0.5..=1.0);
    Duration::from_millis(((ms as f64) * jitter).round() as u64)
}

/// Positive delay requested by a numeric-seconds or HTTP-date `Retry-After` header.
fn parse_retry_after(headers: &HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    if raw.is_empty() {
        return None;
    }
    if let Ok(seconds) = raw.parse::<f64>() {
        return Duration::try_from_secs_f64(seconds)
            .ok()
            .filter(|delay| !delay.is_zero());
    }
    let when = chrono::DateTime::parse_from_rfc2822(raw).ok()?;
    let millis = when.timestamp_millis() - chrono::Utc::now().timestamp_millis();
    (millis > 0).then(|| Duration::from_millis(millis as u64))
}

type BodyStream = stream::BoxStream<'static, reqwest::Result<Bytes>>;

struct SseState {
    body: BodyStream,
    decoder: SseDecoder,
    translator: StreamTranslator,
    idle: Duration,
    done: bool,
}

/// SSE stream with a per-read idle timeout. Dropping it drops the response body and closes the request.
fn stream_sse(response: Response, idle: Duration) -> BoxStream<'static, Result<StreamEvent>> {
    let state = SseState {
        body: response.bytes_stream().boxed(),
        decoder: SseDecoder::new(),
        translator: StreamTranslator::new(),
        idle,
        done: false,
    };
    stream::unfold(state, |mut state| async move {
        loop {
            if state.done {
                return None;
            }
            let read = tokio::time::timeout(state.idle, state.body.next()).await;
            let mut items: Vec<Result<StreamEvent>> = Vec::new();
            match read {
                Err(_) => {
                    state.done = true;
                    items.push(Err(provider_error(
                        "TIMEOUT",
                        "DeepSeek Messages stream idle timeout",
                    )));
                }
                Ok(None) => {
                    state.done = true;
                    if !state.translator.is_done() {
                        items.push(Err(provider_error(
                            "STREAM_CLOSED",
                            "DeepSeek Messages stream ended before message_stop",
                        )));
                    }
                }
                Ok(Some(Err(error))) => {
                    state.done = true;
                    items.push(Err(transport_error(
                        "DeepSeek Messages stream read failed",
                        &error,
                    )));
                }
                Ok(Some(Ok(chunk))) => {
                    let frames = state.decoder.push(&chunk);
                    for frame in frames {
                        match translate::parse_sse_data(&frame) {
                            Err(error) => {
                                items.push(Err(error));
                                state.done = true;
                                break;
                            }
                            Ok(event) => match state.translator.handle(&event) {
                                Err(error) => {
                                    items.push(Err(error));
                                    state.done = true;
                                    break;
                                }
                                Ok(events) => {
                                    items.extend(events.into_iter().map(Ok));
                                    if let Some(error) = state.translator.take_terminal_error() {
                                        items.push(Err(error));
                                        state.done = true;
                                        break;
                                    }
                                    if state.translator.is_done() {
                                        state.done = true;
                                        break;
                                    }
                                }
                            },
                        }
                    }
                }
            }
            if !items.is_empty() {
                return Some((stream::iter(items), state));
            }
        }
    })
    .flatten()
    .boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_is_exponential_jittered_and_capped() {
        for retry in 1..=8 {
            let delay = backoff_delay(retry).as_millis() as u64;
            let expected = (RETRY_BASE_DELAY_MS.saturating_mul(1u64 << (retry - 1).min(16)))
                .min(RETRY_MAX_DELAY_MS);
            assert!(
                delay >= expected / 2 && delay <= expected,
                "retry {retry}: {delay} not within {expected}/2..={expected}"
            );
        }
        assert!(backoff_delay(100).as_millis() as u64 <= RETRY_MAX_DELAY_MS);
    }

    #[test]
    fn retry_after_accepts_seconds_and_http_dates() {
        let mut headers = HeaderMap::new();
        headers.insert(RETRY_AFTER, HeaderValue::from_static("2"));
        assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(2)));
        headers.insert(RETRY_AFTER, HeaderValue::from_static("0.25"));
        assert_eq!(
            parse_retry_after(&headers),
            Some(Duration::from_millis(250))
        );
        headers.insert(RETRY_AFTER, HeaderValue::from_static("0"));
        assert_eq!(parse_retry_after(&headers), None);
        headers.insert(RETRY_AFTER, HeaderValue::from_static("soon"));
        assert_eq!(parse_retry_after(&headers), None);
        headers.insert(RETRY_AFTER, HeaderValue::from_static("not a date at all"));
        assert_eq!(parse_retry_after(&headers), None);
        let future = (chrono::Utc::now() + chrono::Duration::seconds(30)).to_rfc2822();
        headers.insert(RETRY_AFTER, HeaderValue::from_str(&future).unwrap());
        let delay = parse_retry_after(&headers).expect("future HTTP date");
        assert!(delay.as_secs() >= 25 && delay.as_secs() <= 30, "{delay:?}");
        let past = (chrono::Utc::now() - chrono::Duration::seconds(30)).to_rfc2822();
        headers.insert(RETRY_AFTER, HeaderValue::from_str(&past).unwrap());
        assert_eq!(parse_retry_after(&headers), None);
    }
}
