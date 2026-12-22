//! Incremental Server-Sent Events decoder that tolerates arbitrary chunk boundaries.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub id: Option<String>,
}

#[derive(Debug, Default)]
pub struct SseDecoder {
    buffer: Vec<u8>,
    pending: Option<SseEvent>,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed bytes and return every complete event. Incomplete UTF-8 and lines stay buffered.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        loop {
            let Some((end, sep_len)) = find_line_end(&self.buffer) else { break };
            let line_bytes: Vec<u8> = self.buffer.drain(..end + sep_len).take(end).collect();
            let Ok(line) = String::from_utf8(line_bytes) else {
                // A complete line must be valid UTF-8; drop replacement-free garbage rather than hanging.
                continue;
            };
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if line.is_empty() {
                if let Some(event) = self.pending.take() {
                    events.push(event);
                }
                continue;
            }
            if line.starts_with(':') {
                continue;
            }
            let (field, value) = match line.split_once(':') {
                Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
                None => (line, ""),
            };
            let pending = self.pending.get_or_insert_with(|| SseEvent {
                event: None,
                data: String::new(),
                id: None,
            });
            match field {
                "event" => pending.event = Some(value.to_owned()),
                "data" => {
                    if !pending.data.is_empty() {
                        pending.data.push('\n');
                    }
                    pending.data.push_str(value);
                }
                "id" => pending.id = Some(value.to_owned()),
                _ => {}
            }
        }
        events
    }

    pub fn finish(&mut self) -> Option<SseEvent> {
        self.pending.take()
    }
}

fn find_line_end(buf: &[u8]) -> Option<(usize, usize)> {
    let lf = buf.iter().position(|b| *b == b'\n');
    match lf {
        Some(pos) if pos > 0 && buf[pos - 1] == b'\r' => Some((pos - 1, 2)),
        Some(pos) => Some((pos, 1)),
        None => None,
    }
}
