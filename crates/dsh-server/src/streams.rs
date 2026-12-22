use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::State;
use axum::response::Response;
use dsh_core::{BusEvent, DshError};
use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use std::collections::HashMap;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::boot;
use crate::AppState;

pub async fn ws_handler(State(state): State<AppState>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| handle_socket(socket, state))
}

async fn handle_socket(socket: WebSocket, state: AppState) {
    let (mut sink, mut source) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let writer = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });
    let mut streams: HashMap<String, CancellationToken> = HashMap::new();
    while let Some(Ok(message)) = source.next().await {
        let text = match message {
            Message::Text(text) => text.to_string(),
            Message::Close(_) => break,
            _ => continue,
        };
        let Ok(frame) = serde_json::from_str::<Value>(&text) else {
            break;
        };
        let stream_id = frame
            .get("streamId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        match frame.get("type").and_then(Value::as_str) {
            Some("open") => {
                if streams.contains_key(&stream_id) {
                    break;
                }
                let endpoint = frame
                    .get("endpoint")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let payload = frame.get("payload").cloned().unwrap_or_else(|| json!({}));
                let token = CancellationToken::new();
                streams.insert(stream_id.clone(), token.clone());
                let tx = tx.clone();
                let state = state.clone();
                tokio::spawn(async move {
                    if let Err(err) = run_stream(
                        &state,
                        endpoint.clone(),
                        payload,
                        stream_id.clone(),
                        tx.clone(),
                        token,
                    )
                    .await
                    {
                        if !matches!(err, DshError::Cancelled(_)) {
                            let code = error_code(&err);
                            let _ = tx.send(json!({
                                "type": "error",
                                "streamId": stream_id,
                                "error": {"code": code, "message": err.to_string(), "details": {}}
                            }).to_string());
                        }
                    }
                });
            }
            Some("cancel") | Some("end") => {
                if let Some(token) = streams.remove(&stream_id) {
                    token.cancel();
                }
            }
            Some("item") => {}
            _ => break,
        }
    }
    for token in streams.values() {
        token.cancel();
    }
    drop(tx);
    let _ = writer.await;
}

fn error_code(err: &DshError) -> String {
    if let DshError::Other(message) = err {
        if let Some((code, _)) = message.split_once(": ") {
            if code.contains('/') && !code.contains(' ') {
                return code.to_owned();
            }
        }
    }
    err.code().to_owned()
}

async fn run_stream(
    state: &AppState,
    endpoint: String,
    payload: Value,
    stream_id: String,
    tx: mpsc::UnboundedSender<String>,
    token: CancellationToken,
) -> dsh_core::Result<()> {
    let backend = state.backend.clone();
    let send = |value: Value| {
        let _ = tx.send(json!({"type": "item", "streamId": stream_id, "value": value}).to_string());
    };
    match endpoint.as_str() {
        "$events" => {
            let home = std::env::var("USERPROFILE")
                .or_else(|_| std::env::var("HOME"))
                .unwrap_or_default();
            send(
                json!({"type": "ready", "clientId": uuid::Uuid::new_v4().to_string(), "host": {"home": home}}),
            );
            let mut rx = backend.bus.subscribe();
            loop {
                tokio::select! {
                    _ = token.cancelled() => return Ok(()),
                    event = rx.recv() => match event {
                        Ok(BusEvent::Forwarded { event, args }) => send(json!({"type": "emit", "event": event, "args": args})),
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
            }
        }
        "session/control" => {
            let mut projections = serde_json::Map::new();
            for summary in backend.list_sessions()? {
                if let Some(sid) = summary.get("sessionId").and_then(Value::as_str) {
                    if let Ok(log) = backend.load_session(sid) {
                        projections.insert(
                            sid.to_owned(),
                            json!({
                                "asOfSeq": log.last_seq().unwrap_or(-1),
                                "values": backend.projection_values(&log, log.is_blank()),
                            }),
                        );
                    }
                }
            }
            send(json!({"type": "baseline", "value": {"projections": projections}}));
            let mut rx = backend.bus.subscribe();
            loop {
                tokio::select! {
                    _ = token.cancelled() => return Ok(()),
                    event = rx.recv() => match event {
                        Ok(BusEvent::Session { event, .. }) => {
                            if let Some(control) = event.get("control") {
                                send(control.clone());
                            }
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
            }
        }
        "workspace/follow" => {
            send(json!({"type": "baseline", "value": backend.workspaces_baseline()}));
            let mut rx = backend.bus.subscribe();
            loop {
                tokio::select! {
                    _ = token.cancelled() => return Ok(()),
                    event = rx.recv() => match event {
                        Ok(BusEvent::WorkspaceChanged) => send(json!({"type": "replace", "value": backend.workspaces_baseline()})),
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            send(json!({"type": "replace", "value": backend.workspaces_baseline()}));
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
            }
        }
        "session/follow" => {
            let request = payload
                .get("args")
                .and_then(|a| a.get("request"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let sid = request
                .get("sessionId")
                .or_else(|| request.pointer("/address/sessionId"))
                .and_then(Value::as_str)
                .ok_or_else(|| DshError::Protocol("gateway/bad-request: missing sessionId".into()))?
                .to_owned();
            let log = backend.load_session(&sid)?;
            send(backend.follow_snapshot(&log));
            let mut rx = backend.bus.subscribe();
            loop {
                tokio::select! {
                    _ = token.cancelled() => return Ok(()),
                    event = rx.recv() => match event {
                        Ok(BusEvent::Session { session_id, event }) if session_id == sid => {
                            if let Some(live) = event.get("event") {
                                send(json!({"type": "event", "event": live}));
                            } else if let Some(frame) = event.get("assistant") {
                                send(json!({"type": "assistant-stream", "frame": frame}));
                            }
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
            }
        }
        "session/observeEvent" => {
            let request = payload
                .get("args")
                .and_then(|a| a.get("request"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let sid = request
                .get("sessionId")
                .or_else(|| request.pointer("/address/sessionId"))
                .and_then(Value::as_str)
                .ok_or_else(|| DshError::Protocol("gateway/bad-request: missing sessionId".into()))?
                .to_owned();
            backend.load_session(&sid)?;
            send(json!({"type": "ready"}));
            let mut rx = backend.bus.subscribe();
            loop {
                tokio::select! {
                    _ = token.cancelled() => return Ok(()),
                    event = rx.recv() => match event {
                        Ok(BusEvent::Session { session_id, event }) if session_id == sid => {
                            if let Some(live) = event.get("event") {
                                send(json!({"type": "event", "event": live}));
                            }
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
            }
        }
        "session/observeState" => {
            let request = payload
                .get("args")
                .and_then(|a| a.get("request"))
                .cloned()
                .unwrap_or_else(|| json!({}));
            let sid = request
                .get("sessionId")
                .or_else(|| request.pointer("/address/sessionId"))
                .and_then(Value::as_str)
                .ok_or_else(|| DshError::Protocol("gateway/bad-request: missing sessionId".into()))?
                .to_owned();
            send(backend.state_value(&sid)?);
            let mut rx = backend.bus.subscribe();
            loop {
                tokio::select! {
                    _ = token.cancelled() => return Ok(()),
                    event = rx.recv() => match event {
                        Ok(BusEvent::SessionStatus { session_id, .. }) if session_id == sid => send(backend.state_value(&sid)?),
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => send(backend.state_value(&sid)?),
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
            }
        }
        "session/observeProjections" => {
            send(json!({"type": "ready"}));
            let mut rx = backend.bus.subscribe();
            loop {
                tokio::select! {
                    _ = token.cancelled() => return Ok(()),
                    event = rx.recv() => match event {
                        Ok(BusEvent::Session { event, .. }) => {
                            if let Some(control) = event.get("control") {
                                let mut change = control.clone();
                                if let Some(obj) = change.as_object_mut() {
                                    obj.insert("type".into(), json!("projection"));
                                    obj.remove("sessionId");
                                }
                                send(change);
                            }
                        }
                        Ok(_) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => return Ok(()),
                    }
                }
            }
        }
        "remoteAccess/follow" => {
            send(json!({"type": "baseline", "owner": true}));
            token.cancelled().await;
            Ok(())
        }
        "sessionStatus/follow" => {
            send(json!({"type": "baseline", "items": []}));
            token.cancelled().await;
            Ok(())
        }
        "account/watch" => {
            send(json!({
                "type": "snapshot",
                "state": {
                    "status": "signed-out",
                    "attempt": null,
                    "links": {
                        "usageUrl": "https://platform.deepseek.com/usage",
                        "topUpUrl": "https://platform.deepseek.com/top_up"
                    }
                }
            }));
            token.cancelled().await;
            Ok(())
        }
        "connectorAccounts/watch" => {
            send(json!({"accounts": []}));
            token.cancelled().await;
            Ok(())
        }
        "deviceHub/presence" => {
            send(json!({"hostId": state.host_id, "recognition": "browser-profile"}));
            token.cancelled().await;
            Ok(())
        }
        "pluginEvents/follow" => {
            send(json!({"type": "baseline", "graph": boot::graph()}));
            token.cancelled().await;
            Ok(())
        }
        "job/list" => {
            send(json!({"type": "snapshot", "jobs": []}));
            token.cancelled().await;
            Ok(())
        }
        _ => Err(DshError::Other(format!(
            "gateway/invocation-unavailable: no active Remote method exports endpoint {endpoint}"
        ))),
    }
}
