use serde_json::Value;
use tokio::sync::broadcast;

/// Events fanned out to WebSocket streams and live UI transports.
#[derive(Debug, Clone)]
pub enum BusEvent {
    Forwarded { event: String, args: Vec<Value> },
    Session { session_id: String, event: Value },
    SessionStatus { session_id: String, running: bool },
    SessionAdded { summary: Value },
    SessionRemoved { session_id: String },
    SessionActivity { session_id: String, updated_at: i64 },
    WorkspaceChanged,
    PluginChanged,
}

#[derive(Clone)]
pub struct EventBus {
    tx: broadcast::Sender<BusEvent>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new(1024)
    }
}

impl EventBus {
    pub fn new(capacity: usize) -> Self {
        let (tx, _) = broadcast::channel(capacity.max(16));
        Self { tx }
    }
    pub fn subscribe(&self) -> broadcast::Receiver<BusEvent> {
        self.tx.subscribe()
    }
    pub fn send(&self, event: BusEvent) {
        let _ = self.tx.send(event);
    }
    pub fn emit(&self, event: impl Into<String>, args: Vec<Value>) {
        self.send(BusEvent::Forwarded {
            event: event.into(),
            args,
        });
    }
}
