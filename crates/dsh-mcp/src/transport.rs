//! Transports: stdio child process, Streamable HTTP and legacy SSE.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use dsh_core::{DshError, Result};
use futures_util::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, CONTENT_TYPE};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::{oneshot, Mutex as AsyncMutex};
use tokio::task::JoinHandle;
use url::Url;

use crate::jsonrpc::{
    cancelled_notification, id_as_u64, notification_message, parse_messages,
    reply_to_server_request, request_message, RpcMessage, SseEvent, SseParser,
};
use crate::{McpTransportConfig, MAX_MESSAGE_BYTES};

const SHUTDOWN_GRACE: Duration = Duration::from_secs(2);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

type PendingMap = Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>;

fn lock<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn fail_pending(pending: &PendingMap, message: &str) {
    let entries: Vec<_> = lock(pending).drain().collect();
    for (_, sender) in entries {
        let _ = sender.send(Err(DshError::Mcp(message.to_string())));
    }
}

fn deliver_response(pending: &PendingMap, id: &Value, outcome: Result<Value>) -> bool {
    let Some(id) = id_as_u64(id) else {
        tracing::debug!(%id, "ignoring MCP response with a non-numeric id");
        return false;
    };
    let sender = lock(pending).remove(&id);
    match sender {
        Some(sender) => {
            let _ = sender.send(outcome);
            true
        }
        None => {
            tracing::debug!(
                request_id = id,
                "ignoring MCP response for an unknown or cancelled request"
            );
            false
        }
    }
}

fn handle_notification(server: &str, method: &str, params: Option<&Value>) {
    if method == "notifications/cancelled" {
        tracing::debug!(server, ?params, "MCP server cancelled a request");
    } else {
        tracing::debug!(server, method, ?params, "MCP server notification");
    }
}

fn spawn_cancel(future: impl Future<Output = ()> + Send + 'static) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(future);
    }
}

/// Removes a pending request and sends a cancellation notification when dropped before disarm.
struct CancelGuard {
    pending: Option<(PendingMap, u64)>,
    on_cancel: Option<Box<dyn FnOnce() + Send>>,
}

impl CancelGuard {
    fn new(pending: Option<(PendingMap, u64)>, on_cancel: impl FnOnce() + Send + 'static) -> Self {
        Self {
            pending,
            on_cancel: Some(Box::new(on_cancel)),
        }
    }

    fn disarm(&mut self) {
        self.pending = None;
        self.on_cancel = None;
    }
}

impl Drop for CancelGuard {
    fn drop(&mut self) {
        if let Some((pending, id)) = self.pending.take() {
            lock(&pending).remove(&id);
        }
        if let Some(on_cancel) = self.on_cancel.take() {
            on_cancel();
        }
    }
}

/// Read one newline-delimited message, refusing lines longer than `max` bytes.
async fn read_bounded_line<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max: usize,
) -> std::io::Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    loop {
        let available = reader.fill_buf().await?;
        if available.is_empty() {
            return Ok(if out.is_empty() { None } else { Some(out) });
        }
        if let Some(pos) = available.iter().position(|b| *b == b'\n') {
            out.extend_from_slice(&available[..pos]);
            reader.consume(pos + 1);
            if out.len() > max {
                return Err(oversized(max));
            }
            if out.last() == Some(&b'\r') {
                out.pop();
            }
            return Ok(Some(out));
        }
        let len = available.len();
        out.extend_from_slice(available);
        reader.consume(len);
        if out.len() > max {
            return Err(oversized(max));
        }
    }
}

fn oversized(max: usize) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("MCP message exceeds {max} bytes"),
    )
}

fn timeout_error(method: &str, timeout: Duration) -> DshError {
    DshError::Mcp(format!(
        "MCP request '{method}' timed out after {} ms",
        timeout.as_millis()
    ))
}

// ---------------------------------------------------------------------------
// stdio
// ---------------------------------------------------------------------------

struct StdioWriter {
    stdin: AsyncMutex<Option<ChildStdin>>,
}

impl StdioWriter {
    async fn send(&self, message: &Value) -> Result<()> {
        let mut encoded = serde_json::to_vec(message)?;
        if encoded.len() > MAX_MESSAGE_BYTES {
            return Err(DshError::Protocol(format!(
                "MCP message exceeds {MAX_MESSAGE_BYTES} bytes"
            )));
        }
        encoded.push(b'\n');
        let mut guard = self.stdin.lock().await;
        let stdin = guard
            .as_mut()
            .ok_or_else(|| DshError::Mcp("MCP stdio stdin is closed".to_string()))?;
        stdin
            .write_all(&encoded)
            .await
            .map_err(|e| DshError::Mcp(format!("failed to write to MCP server: {e}")))?;
        stdin
            .flush()
            .await
            .map_err(|e| DshError::Mcp(format!("failed to flush MCP server stdin: {e}")))?;
        Ok(())
    }

    async fn close(&self) {
        let mut guard = self.stdin.lock().await;
        if let Some(mut stdin) = guard.take() {
            let _ = stdin.shutdown().await;
        }
    }
}

pub(crate) struct StdioTransport {
    name: String,
    writer: Arc<StdioWriter>,
    child: StdMutex<Option<Child>>,
    pending: PendingMap,
    next_id: AtomicU64,
    reader_task: StdMutex<Option<JoinHandle<()>>>,
    stderr_task: StdMutex<Option<JoinHandle<()>>>,
    closed: AtomicBool,
}

impl StdioTransport {
    fn spawn(
        name: &str,
        command: &str,
        args: &[String],
        env: &BTreeMap<String, String>,
        cwd: Option<&Path>,
    ) -> Result<Self> {
        let mut cmd = Command::new(command);
        cmd.args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        for (key, value) in env {
            cmd.env(key, value);
        }
        let mut child = cmd.spawn().map_err(|e| {
            DshError::Mcp(format!(
                "failed to spawn MCP server '{name}' ({command}): {e}"
            ))
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| DshError::Mcp("MCP server stdin was not piped".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| DshError::Mcp("MCP server stdout was not piped".to_string()))?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| DshError::Mcp("MCP server stderr was not piped".to_string()))?;

        let writer = Arc::new(StdioWriter {
            stdin: AsyncMutex::new(Some(stdin)),
        });
        let pending: PendingMap = Arc::new(StdMutex::new(HashMap::new()));
        let server_name = name.to_string();
        let reader_task = tokio::spawn(stdio_reader(
            stdout,
            writer.clone(),
            pending.clone(),
            server_name.clone(),
        ));
        let stderr_name = name.to_string();
        let stderr_task = tokio::spawn(async move { drain_stderr(stderr, stderr_name).await });

        Ok(Self {
            name: name.to_string(),
            writer,
            child: StdMutex::new(Some(child)),
            pending,
            next_id: AtomicU64::new(1),
            reader_task: StdMutex::new(Some(reader_task)),
            stderr_task: StdMutex::new(Some(stderr_task)),
            closed: AtomicBool::new(false),
        })
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(DshError::Mcp("MCP client is shut down".to_string()));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let message = request_message(id, method, params);
        let (sender, receiver) = oneshot::channel();
        lock(&self.pending).insert(id, sender);
        let writer = self.writer.clone();
        let mut guard = CancelGuard::new(Some((self.pending.clone(), id)), move || {
            spawn_cancel(async move {
                let _ = writer
                    .send(&cancelled_notification(id, "client cancelled or timed out"))
                    .await;
            });
        });
        if let Err(error) = self.writer.send(&message).await {
            guard.disarm();
            lock(&self.pending).remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(outcome)) => {
                guard.disarm();
                outcome
            }
            Ok(Err(_)) => {
                guard.disarm();
                Err(DshError::Mcp(format!(
                    "MCP connection closed before responding to '{method}'"
                )))
            }
            Err(_) => Err(timeout_error(method, timeout)),
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(DshError::Mcp("MCP client is shut down".to_string()));
        }
        self.writer
            .send(&notification_message(method, params))
            .await
    }

    async fn shutdown(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.writer.close().await;
        let child = lock(&self.child).take();
        if let Some(mut child) = child {
            if tokio::time::timeout(SHUTDOWN_GRACE, child.wait())
                .await
                .is_err()
            {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
        if let Some(task) = lock(&self.reader_task).take() {
            task.abort();
        }
        if let Some(task) = lock(&self.stderr_task).take() {
            task.abort();
        }
        fail_pending(
            &self.pending,
            &format!("MCP server '{}' was shut down", self.name),
        );
        Ok(())
    }
}

impl Drop for StdioTransport {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.reader_task).take() {
            task.abort();
        }
        if let Some(task) = lock(&self.stderr_task).take() {
            task.abort();
        }
        if let Some(child) = lock(&self.child).as_mut() {
            let _ = child.start_kill();
        }
    }
}

async fn drain_stderr(mut stderr: tokio::process::ChildStderr, server: String) {
    let mut buf = [0u8; 4096];
    let mut partial = String::new();
    loop {
        match stderr.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                partial.push_str(&String::from_utf8_lossy(&buf[..n]));
                while let Some(pos) = partial.find('\n') {
                    let line: String = partial.drain(..=pos).collect();
                    let line = line.trim_end();
                    if !line.is_empty() {
                        tracing::debug!(target: "dsh_mcp::stderr", server = %server, "{line}");
                    }
                }
                if partial.len() > 64 * 1024 {
                    tracing::debug!(target: "dsh_mcp::stderr", server = %server, "{}", partial.trim_end());
                    partial.clear();
                }
            }
        }
    }
    let rest = partial.trim_end();
    if !rest.is_empty() {
        tracing::debug!(target: "dsh_mcp::stderr", server = %server, "{rest}");
    }
}

async fn stdio_reader(
    stdout: ChildStdout,
    writer: Arc<StdioWriter>,
    pending: PendingMap,
    server: String,
) {
    let mut reader = BufReader::new(stdout);
    let failure;
    loop {
        match read_bounded_line(&mut reader, MAX_MESSAGE_BYTES).await {
            Ok(Some(line)) => {
                if line.iter().all(|b| b.is_ascii_whitespace()) {
                    continue;
                }
                let value: Value = match serde_json::from_slice(&line) {
                    Ok(value) => value,
                    Err(error) => {
                        tracing::warn!(server = %server, "ignoring malformed JSON from MCP server: {error}");
                        continue;
                    }
                };
                let messages = match parse_messages(value) {
                    Ok(messages) => messages,
                    Err(error) => {
                        tracing::warn!(server = %server, "ignoring invalid JSON-RPC message from MCP server: {error}");
                        continue;
                    }
                };
                for message in messages {
                    match message {
                        RpcMessage::Response { id, result } => {
                            deliver_response(&pending, &id, Ok(result));
                        }
                        RpcMessage::Error { id, error } => {
                            deliver_response(&pending, &id, Err(error.to_dsh_error()));
                        }
                        RpcMessage::Request { id, method, params } => {
                            let reply = reply_to_server_request(&id, &method, params.as_ref());
                            if let Err(error) = writer.send(&reply).await {
                                tracing::warn!(server = %server, "failed to answer MCP server request '{method}': {error}");
                            }
                        }
                        RpcMessage::Notification { method, params } => {
                            handle_notification(&server, &method, params.as_ref());
                        }
                    }
                }
            }
            Ok(None) => {
                failure = format!("MCP server '{server}' closed stdout");
                break;
            }
            Err(error) => {
                failure = format!("MCP stdio read failed for server '{server}': {error}");
                break;
            }
        }
    }
    fail_pending(&pending, &failure);
}

// ---------------------------------------------------------------------------
// HTTP shared helpers
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct HttpCore {
    client: reqwest::Client,
    url: Url,
    headers: HeaderMap,
}

impl HttpCore {
    fn new(raw_url: &str, headers: &BTreeMap<String, String>) -> Result<Self> {
        let url = Url::parse(raw_url)
            .map_err(|e| DshError::Config(format!("invalid MCP URL '{raw_url}': {e}")))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(DshError::Config(format!(
                "MCP URL must use http or https: {url}"
            )));
        }
        let mut parsed_headers = HeaderMap::new();
        for (name, value) in headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| DshError::Config(format!("invalid MCP header name '{name}': {e}")))?;
            let value = HeaderValue::from_str(value).map_err(|e| {
                DshError::Config(format!("invalid MCP header value for '{name}': {e}"))
            })?;
            parsed_headers.insert(name, value);
        }
        let client = reqwest::Client::builder()
            .user_agent(concat!("dsh-mcp/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| DshError::Mcp(format!("failed to build HTTP client: {e}")))?;
        Ok(Self {
            client,
            url,
            headers: parsed_headers,
        })
    }

    /// Default headers first, then configured headers (configured ones win).
    fn headers_with(&self, defaults: &[(&'static str, &'static str)]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for (name, value) in defaults {
            headers.insert(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        for (name, value) in &self.headers {
            headers.insert(name.clone(), value.clone());
        }
        headers
    }

    fn set_header(headers: &mut HeaderMap, name: &'static str, value: &str) {
        if let Ok(value) = HeaderValue::from_str(value) {
            headers.insert(HeaderName::from_static(name), value);
        }
    }
}

async fn read_body_bounded(response: reqwest::Response, max: usize) -> Result<Vec<u8>> {
    if let Some(length) = response.content_length() {
        if length > max as u64 {
            return Err(DshError::Protocol(format!(
                "MCP message exceeds {max} bytes"
            )));
        }
    }
    let mut out = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk
            .map_err(|e| DshError::Mcp(format!("failed to read MCP HTTP response body: {e}")))?;
        if out.len() + chunk.len() > max {
            return Err(DshError::Protocol(format!(
                "MCP message exceeds {max} bytes"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

async fn error_body(response: reqwest::Response) -> String {
    let bytes = read_body_bounded(response, 4096).await.unwrap_or_default();
    String::from_utf8_lossy(&bytes)
        .trim()
        .chars()
        .take(512)
        .collect()
}

// ---------------------------------------------------------------------------
// Streamable HTTP
// ---------------------------------------------------------------------------

pub(crate) struct HttpTransport {
    core: HttpCore,
    session_id: StdMutex<Option<String>>,
    protocol_version: StdMutex<Option<String>>,
    next_id: AtomicU64,
    closed: AtomicBool,
}

impl HttpTransport {
    fn new(url: &str, headers: &BTreeMap<String, String>) -> Result<Self> {
        Ok(Self {
            core: HttpCore::new(url, headers)?,
            session_id: StdMutex::new(None),
            protocol_version: StdMutex::new(None),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        })
    }

    fn set_protocol_version(&self, version: &str) {
        *lock(&self.protocol_version) = Some(version.to_string());
    }

    async fn post_message(&self, message: &Value) -> Result<reqwest::Response> {
        let mut headers = self.core.headers_with(&[
            ("accept", "application/json, text/event-stream"),
            ("content-type", "application/json"),
        ]);
        let session = lock(&self.session_id).clone();
        let version = lock(&self.protocol_version).clone();
        if let Some(session) = session.as_deref() {
            HttpCore::set_header(&mut headers, "mcp-session-id", session);
        }
        if let Some(version) = version.as_deref() {
            HttpCore::set_header(&mut headers, "mcp-protocol-version", version);
        }
        let response = self
            .core
            .client
            .post(self.core.url.clone())
            .headers(headers)
            .body(serde_json::to_vec(message)?)
            .send()
            .await
            .map_err(|e| DshError::Mcp(format!("MCP HTTP request failed: {e}")))?;
        if let Some(session) = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
        {
            *lock(&self.session_id) = Some(session.to_string());
        }
        Ok(response)
    }

    async fn answer_server_request(
        &self,
        id: &Value,
        method: &str,
        params: Option<&Value>,
    ) -> Result<()> {
        let reply = reply_to_server_request(id, method, params);
        let response = self.post_message(&reply).await?;
        if !response.status().is_success() {
            let status = response.status();
            return Err(DshError::Mcp(format!(
                "MCP server rejected a reply to '{method}': HTTP {status}"
            )));
        }
        Ok(())
    }

    async fn roundtrip(&self, id: u64, message: &Value) -> Result<Value> {
        let response = self.post_message(message).await?;
        let status = response.status();
        if !status.is_success() {
            let body = error_body(response).await;
            return Err(DshError::Mcp(format!(
                "MCP HTTP server returned {status}: {body}"
            )));
        }
        let is_sse = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(|value| value.to_ascii_lowercase().contains("text/event-stream"))
            .unwrap_or(false);
        if is_sse {
            let mut parser = SseParser::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk
                    .map_err(|e| DshError::Mcp(format!("MCP SSE response read failed: {e}")))?;
                for event in parser.push(&chunk)? {
                    if event.event != "message" || event.data.trim().is_empty() {
                        continue;
                    }
                    let value: Value = serde_json::from_str(&event.data).map_err(|e| {
                        DshError::Protocol(format!("MCP SSE event data is not JSON: {e}"))
                    })?;
                    for incoming in parse_messages(value)? {
                        match incoming {
                            RpcMessage::Response { id: rid, result }
                                if id_as_u64(&rid) == Some(id) =>
                            {
                                return Ok(result)
                            }
                            RpcMessage::Error { id: rid, error } if id_as_u64(&rid) == Some(id) => {
                                return Err(error.to_dsh_error());
                            }
                            RpcMessage::Request {
                                id: rid,
                                method,
                                params,
                            } => {
                                self.answer_server_request(&rid, &method, params.as_ref())
                                    .await?;
                            }
                            RpcMessage::Notification { method, params } => {
                                handle_notification("http", &method, params.as_ref());
                            }
                            other => tracing::debug!(
                                "ignoring MCP message while waiting for response {id}: {other:?}"
                            ),
                        }
                    }
                }
            }
            return Err(DshError::Mcp(format!(
                "MCP SSE stream ended without a response for request {id}"
            )));
        }
        let body = read_body_bounded(response, MAX_MESSAGE_BYTES).await?;
        if body.is_empty() {
            return Err(DshError::Mcp(format!(
                "MCP HTTP server returned an empty response for request {id}"
            )));
        }
        let value: Value = serde_json::from_slice(&body)
            .map_err(|e| DshError::Protocol(format!("MCP HTTP response is not JSON: {e}")))?;
        for incoming in parse_messages(value)? {
            match incoming {
                RpcMessage::Response { id: rid, result } if id_as_u64(&rid) == Some(id) => {
                    return Ok(result)
                }
                RpcMessage::Error { id: rid, error } if id_as_u64(&rid) == Some(id) => {
                    return Err(error.to_dsh_error())
                }
                RpcMessage::Request {
                    id: rid,
                    method,
                    params,
                } => {
                    self.answer_server_request(&rid, &method, params.as_ref())
                        .await?;
                }
                RpcMessage::Notification { method, params } => {
                    handle_notification("http", &method, params.as_ref())
                }
                other => tracing::debug!(
                    "ignoring MCP message while waiting for response {id}: {other:?}"
                ),
            }
        }
        Err(DshError::Protocol(format!(
            "MCP HTTP response did not contain a response for request {id}"
        )))
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(DshError::Mcp("MCP client is shut down".to_string()));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let message = request_message(id, method, params);
        let core = self.core.clone();
        let session = lock(&self.session_id).clone();
        let version = lock(&self.protocol_version).clone();
        let mut guard = CancelGuard::new(None, move || {
            spawn_cancel(async move {
                let _ = post_cancelled(&core, session.as_deref(), version.as_deref(), id).await;
            });
        });
        match tokio::time::timeout(timeout, self.roundtrip(id, &message)).await {
            Ok(outcome) => {
                guard.disarm();
                outcome
            }
            Err(_) => Err(timeout_error(method, timeout)),
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>, timeout: Duration) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(DshError::Mcp("MCP client is shut down".to_string()));
        }
        let message = notification_message(method, params);
        let send = async {
            let response = self.post_message(&message).await?;
            let status = response.status();
            if !status.is_success() {
                let body = error_body(response).await;
                return Err(DshError::Mcp(format!(
                    "MCP HTTP server returned {status}: {body}"
                )));
            }
            Ok(())
        };
        match tokio::time::timeout(timeout, send).await {
            Ok(outcome) => outcome,
            Err(_) => Err(timeout_error(method, timeout)),
        }
    }

    async fn shutdown(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        let session = lock(&self.session_id).take();
        let Some(session) = session else {
            return Ok(());
        };
        let mut headers = self.core.headers_with(&[]);
        HttpCore::set_header(&mut headers, "mcp-session-id", &session);
        if let Some(version) = lock(&self.protocol_version).clone() {
            HttpCore::set_header(&mut headers, "mcp-protocol-version", &version);
        }
        let request = self
            .core
            .client
            .delete(self.core.url.clone())
            .headers(headers)
            .send();
        match tokio::time::timeout(SHUTDOWN_TIMEOUT, request).await {
            Ok(Ok(response)) if response.status().is_success() => {}
            Ok(Ok(response)) => {
                tracing::debug!(status = %response.status(), "MCP HTTP session delete was rejected")
            }
            Ok(Err(error)) => tracing::debug!(%error, "MCP HTTP session delete failed"),
            Err(_) => tracing::debug!("MCP HTTP session delete timed out"),
        }
        Ok(())
    }
}

async fn post_cancelled(
    core: &HttpCore,
    session: Option<&str>,
    version: Option<&str>,
    id: u64,
) -> Result<()> {
    let mut headers = core.headers_with(&[
        ("accept", "application/json, text/event-stream"),
        ("content-type", "application/json"),
    ]);
    if let Some(session) = session {
        HttpCore::set_header(&mut headers, "mcp-session-id", session);
    }
    if let Some(version) = version {
        HttpCore::set_header(&mut headers, "mcp-protocol-version", version);
    }
    let response = core
        .client
        .post(core.url.clone())
        .headers(headers)
        .body(serde_json::to_vec(&cancelled_notification(
            id,
            "request cancelled or timed out",
        ))?)
        .send()
        .await
        .map_err(|e| DshError::Mcp(format!("MCP cancellation notification failed: {e}")))?;
    if !response.status().is_success() {
        return Err(DshError::Mcp(format!(
            "MCP cancellation notification returned HTTP {}",
            response.status()
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Legacy SSE
// ---------------------------------------------------------------------------

fn resolve_sse_endpoint(base: &Url, endpoint: &str) -> Result<Url> {
    let endpoint = endpoint.trim();
    if endpoint.is_empty() {
        return Err(DshError::Mcp(
            "MCP SSE endpoint event has empty data".to_string(),
        ));
    }
    let url = base
        .join(endpoint)
        .map_err(|e| DshError::Mcp(format!("invalid MCP SSE endpoint '{endpoint}': {e}")))?;
    let same_origin = url.scheme() == base.scheme()
        && url.host_str() == base.host_str()
        && url.port_or_known_default() == base.port_or_known_default();
    if !same_origin {
        return Err(DshError::Mcp(format!(
            "MCP SSE endpoint {url} is not same-origin with {base}"
        )));
    }
    Ok(url)
}

pub(crate) struct SseTransport {
    core: HttpCore,
    endpoint: Arc<StdMutex<Option<Url>>>,
    pending: PendingMap,
    next_id: AtomicU64,
    reader_task: StdMutex<Option<JoinHandle<()>>>,
    closed: AtomicBool,
}

impl SseTransport {
    fn new(url: &str, headers: &BTreeMap<String, String>) -> Result<Self> {
        Ok(Self {
            core: HttpCore::new(url, headers)?,
            endpoint: Arc::new(StdMutex::new(None)),
            pending: Arc::new(StdMutex::new(HashMap::new())),
            next_id: AtomicU64::new(1),
            reader_task: StdMutex::new(None),
            closed: AtomicBool::new(false),
        })
    }

    async fn open(&self, timeout: Duration) -> Result<()> {
        let headers = self.core.headers_with(&[
            ("accept", "text/event-stream"),
            ("cache-control", "no-cache"),
        ]);
        let response = match tokio::time::timeout(
            timeout,
            self.core
                .client
                .get(self.core.url.clone())
                .headers(headers)
                .send(),
        )
        .await
        {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                return Err(DshError::Mcp(format!("MCP SSE connection failed: {error}")))
            }
            Err(_) => {
                return Err(DshError::Mcp(format!(
                    "MCP SSE connection timed out after {} ms",
                    timeout.as_millis()
                )))
            }
        };
        let status = response.status();
        if !status.is_success() {
            let body = error_body(response).await;
            return Err(DshError::Mcp(format!(
                "MCP SSE server returned {status}: {body}"
            )));
        }
        let (endpoint_sender, endpoint_receiver) =
            oneshot::channel::<std::result::Result<Url, String>>();
        let task = tokio::spawn(sse_reader(
            response,
            self.core.clone(),
            self.pending.clone(),
            self.endpoint.clone(),
            Some(endpoint_sender),
        ));
        *lock(&self.reader_task) = Some(task);
        let outcome = match tokio::time::timeout(timeout, endpoint_receiver).await {
            Ok(Ok(Ok(_url))) => Ok(()),
            Ok(Ok(Err(message))) => {
                Err(DshError::Mcp(format!("MCP SSE endpoint error: {message}")))
            }
            Ok(Err(_)) => Err(DshError::Mcp(
                "MCP SSE stream ended before announcing an endpoint".to_string(),
            )),
            Err(_) => Err(DshError::Mcp(format!(
                "MCP SSE server did not send an endpoint event within {} ms",
                timeout.as_millis()
            ))),
        };
        if outcome.is_err() {
            if let Some(task) = lock(&self.reader_task).take() {
                task.abort();
            }
            fail_pending(&self.pending, "MCP SSE connection failed");
        }
        outcome
    }

    async fn post(&self, message: &Value) -> Result<Option<Vec<u8>>> {
        let endpoint = lock(&self.endpoint)
            .clone()
            .ok_or_else(|| DshError::Mcp("MCP SSE endpoint is not established".to_string()))?;
        let headers = self.core.headers_with(&[
            ("accept", "application/json, text/event-stream"),
            ("content-type", "application/json"),
        ]);
        let response = self
            .core
            .client
            .post(endpoint)
            .headers(headers)
            .body(serde_json::to_vec(message)?)
            .send()
            .await
            .map_err(|e| DshError::Mcp(format!("MCP SSE POST failed: {e}")))?;
        let status = response.status();
        if !status.is_success() {
            let body = error_body(response).await;
            return Err(DshError::Mcp(format!(
                "MCP SSE POST returned {status}: {body}"
            )));
        }
        let body = read_body_bounded(response, MAX_MESSAGE_BYTES).await?;
        Ok(if body.is_empty() { None } else { Some(body) })
    }

    async fn handle_inline_body(&self, body: &[u8]) -> Result<()> {
        let value: Value = serde_json::from_slice(body)
            .map_err(|e| DshError::Protocol(format!("MCP SSE POST response is not JSON: {e}")))?;
        let endpoint = lock(&self.endpoint).clone();
        for message in parse_messages(value)? {
            match message {
                RpcMessage::Response { id, result } => {
                    deliver_response(&self.pending, &id, Ok(result));
                }
                RpcMessage::Error { id, error } => {
                    deliver_response(&self.pending, &id, Err(error.to_dsh_error()));
                }
                RpcMessage::Request { id, method, params } => {
                    if let Some(endpoint) = endpoint.as_ref() {
                        let reply = reply_to_server_request(&id, &method, params.as_ref());
                        post_sse_reply(&self.core, endpoint, &reply).await?;
                    }
                }
                RpcMessage::Notification { method, params } => {
                    handle_notification("sse", &method, params.as_ref())
                }
            }
        }
        Ok(())
    }

    async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(DshError::Mcp("MCP client is shut down".to_string()));
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let message = request_message(id, method, params);
        let (sender, receiver) = oneshot::channel();
        lock(&self.pending).insert(id, sender);
        let core = self.core.clone();
        let endpoint_slot = self.endpoint.clone();
        let mut guard = CancelGuard::new(Some((self.pending.clone(), id)), move || {
            spawn_cancel(async move {
                let endpoint = lock(&endpoint_slot).clone();
                if let Some(endpoint) = endpoint {
                    let _ = post_sse_reply(
                        &core,
                        &endpoint,
                        &cancelled_notification(id, "client cancelled or timed out"),
                    )
                    .await;
                }
            });
        });
        let body = match self.post(&message).await {
            Ok(body) => body,
            Err(error) => {
                guard.disarm();
                lock(&self.pending).remove(&id);
                return Err(error);
            }
        };
        if let Some(body) = body {
            if let Err(error) = self.handle_inline_body(&body).await {
                guard.disarm();
                lock(&self.pending).remove(&id);
                return Err(error);
            }
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(outcome)) => {
                guard.disarm();
                outcome
            }
            Ok(Err(_)) => {
                guard.disarm();
                Err(DshError::Mcp(format!(
                    "MCP SSE stream closed before responding to '{method}'"
                )))
            }
            Err(_) => Err(timeout_error(method, timeout)),
        }
    }

    async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(DshError::Mcp("MCP client is shut down".to_string()));
        }
        let body = self.post(&notification_message(method, params)).await?;
        if let Some(body) = body {
            self.handle_inline_body(&body).await?;
        }
        Ok(())
    }

    async fn shutdown(&self) -> Result<()> {
        if self.closed.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        if let Some(task) = lock(&self.reader_task).take() {
            task.abort();
        }
        fail_pending(&self.pending, "MCP SSE client was shut down");
        Ok(())
    }
}

impl Drop for SseTransport {
    fn drop(&mut self) {
        if let Some(task) = lock(&self.reader_task).take() {
            task.abort();
        }
    }
}

async fn post_sse_reply(core: &HttpCore, endpoint: &Url, message: &Value) -> Result<()> {
    let headers = core.headers_with(&[
        ("accept", "application/json, text/event-stream"),
        ("content-type", "application/json"),
    ]);
    let response = core
        .client
        .post(endpoint.clone())
        .headers(headers)
        .body(serde_json::to_vec(message)?)
        .send()
        .await
        .map_err(|e| DshError::Mcp(format!("MCP SSE POST failed: {e}")))?;
    if !response.status().is_success() {
        return Err(DshError::Mcp(format!(
            "MCP SSE POST returned HTTP {}",
            response.status()
        )));
    }
    Ok(())
}

async fn sse_reader(
    response: reqwest::Response,
    core: HttpCore,
    pending: PendingMap,
    endpoint_slot: Arc<StdMutex<Option<Url>>>,
    mut endpoint_sender: Option<oneshot::Sender<std::result::Result<Url, String>>>,
) {
    let mut parser = SseParser::new();
    let mut stream = response.bytes_stream();
    let mut endpoint: Option<Url> = None;
    let failure;
    loop {
        let chunk = match stream.next().await {
            Some(Ok(chunk)) => chunk,
            Some(Err(error)) => {
                failure = format!("MCP SSE stream read failed: {error}");
                break;
            }
            None => {
                failure = "MCP SSE stream closed".to_string();
                break;
            }
        };
        let events = match parser.push(&chunk) {
            Ok(events) => events,
            Err(error) => {
                failure = format!("MCP SSE protocol error: {error}");
                break;
            }
        };
        for event in events {
            match event.event.as_str() {
                "endpoint" => match resolve_sse_endpoint(&core.url, &event.data) {
                    Ok(url) => {
                        if endpoint.is_none() {
                            endpoint = Some(url.clone());
                            *lock(&endpoint_slot) = Some(url.clone());
                            if let Some(sender) = endpoint_sender.take() {
                                let _ = sender.send(Ok(url));
                            }
                        }
                    }
                    Err(error) => {
                        if let Some(sender) = endpoint_sender.take() {
                            let _ = sender.send(Err(error.to_string()));
                        }
                        tracing::warn!("{error}");
                    }
                },
                "message" => {
                    if let Err(error) =
                        handle_sse_message(&event, &core, &pending, endpoint.as_ref()).await
                    {
                        tracing::warn!(server = %core.url, "ignoring MCP SSE message: {error}");
                    }
                }
                other => tracing::debug!(event = other, "ignoring MCP SSE event"),
            }
        }
    }
    if let Some(sender) = endpoint_sender.take() {
        let _ = sender.send(Err(failure.clone()));
    }
    fail_pending(&pending, &failure);
}

async fn handle_sse_message(
    event: &SseEvent,
    core: &HttpCore,
    pending: &PendingMap,
    endpoint: Option<&Url>,
) -> Result<()> {
    if event.data.trim().is_empty() {
        return Ok(());
    }
    let value: Value = serde_json::from_str(&event.data)
        .map_err(|e| DshError::Protocol(format!("MCP SSE event data is not JSON: {e}")))?;
    for message in parse_messages(value)? {
        match message {
            RpcMessage::Response { id, result } => {
                deliver_response(pending, &id, Ok(result));
            }
            RpcMessage::Error { id, error } => {
                deliver_response(pending, &id, Err(error.to_dsh_error()));
            }
            RpcMessage::Request { id, method, params } => {
                if let Some(endpoint) = endpoint {
                    let reply = reply_to_server_request(&id, &method, params.as_ref());
                    if let Err(error) = post_sse_reply(core, endpoint, &reply).await {
                        tracing::warn!(server = %core.url, "failed to answer MCP server request '{method}': {error}");
                    }
                }
            }
            RpcMessage::Notification { method, params } => {
                handle_notification(core.url.as_str(), &method, params.as_ref())
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Transport facade
// ---------------------------------------------------------------------------

pub(crate) enum Transport {
    Stdio(StdioTransport),
    Http(HttpTransport),
    Sse(SseTransport),
}

impl Transport {
    pub(crate) async fn start(
        name: &str,
        config: &McpTransportConfig,
        timeout: Duration,
    ) -> Result<Self> {
        match config {
            McpTransportConfig::Stdio {
                command,
                args,
                env,
                cwd,
            } => Ok(Self::Stdio(StdioTransport::spawn(
                name,
                command,
                args,
                env,
                cwd.as_deref(),
            )?)),
            McpTransportConfig::Http { url, headers } => {
                Ok(Self::Http(HttpTransport::new(url, headers)?))
            }
            McpTransportConfig::Sse { url, headers } => {
                let sse = SseTransport::new(url, headers)?;
                sse.open(timeout).await?;
                Ok(Self::Sse(sse))
            }
        }
    }

    pub(crate) async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        match self {
            Self::Stdio(transport) => transport.request(method, params, timeout).await,
            Self::Http(transport) => transport.request(method, params, timeout).await,
            Self::Sse(transport) => transport.request(method, params, timeout).await,
        }
    }

    pub(crate) async fn notify(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<()> {
        match self {
            Self::Stdio(transport) => transport.notify(method, params).await,
            Self::Http(transport) => transport.notify(method, params, timeout).await,
            Self::Sse(transport) => transport.notify(method, params).await,
        }
    }

    pub(crate) async fn shutdown(&self) -> Result<()> {
        match self {
            Self::Stdio(transport) => transport.shutdown().await,
            Self::Http(transport) => transport.shutdown().await,
            Self::Sse(transport) => transport.shutdown().await,
        }
    }

    pub(crate) fn set_protocol_version(&self, version: &str) {
        if let Self::Http(transport) = self {
            transport.set_protocol_version(version);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bounded_line_reader_reads_lines_and_rejects_oversized_ones() {
        let mut reader = BufReader::new(&b"one\r\ntwo\nthree"[..]);
        assert_eq!(
            read_bounded_line(&mut reader, 8).await.unwrap(),
            Some(b"one".to_vec())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 8).await.unwrap(),
            Some(b"two".to_vec())
        );
        assert_eq!(
            read_bounded_line(&mut reader, 8).await.unwrap(),
            Some(b"three".to_vec())
        );
        assert_eq!(read_bounded_line(&mut reader, 8).await.unwrap(), None);

        let mut reader = BufReader::new(&b"0123456789\n"[..]);
        let error = read_bounded_line(&mut reader, 4).await.unwrap_err();
        assert!(error.to_string().contains("exceeds"), "{error}");
    }

    #[test]
    fn sse_endpoint_resolution_keeps_origin() {
        let base = Url::parse("http://127.0.0.1:9000/sse").unwrap();
        let resolved = resolve_sse_endpoint(&base, "/messages?sessionId=abc").unwrap();
        assert_eq!(
            resolved.as_str(),
            "http://127.0.0.1:9000/messages?sessionId=abc"
        );
        assert!(resolve_sse_endpoint(&base, "http://evil.example/messages").is_err());
        assert!(resolve_sse_endpoint(&base, "  ").is_err());
    }

    #[tokio::test]
    async fn failed_pending_requests_report_shutdown() {
        let pending: PendingMap = Arc::new(StdMutex::new(HashMap::new()));
        let (sender, receiver) = oneshot::channel();
        lock(&pending).insert(1, sender);
        fail_pending(&pending, "closed");
        let outcome = receiver.await.unwrap();
        assert!(matches!(outcome, Err(DshError::Mcp(message)) if message == "closed"));
        assert!(lock(&pending).is_empty());
    }
}
