//! Incremental Server-Sent Events decoder that tolerates arbitrary chunk boundaries.

/// One complete SSE frame. `event` is absent when the frame declared no event name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
    pub id: Option<String>,
}

/// Byte-oriented SSE decoder: chunks may split lines, UTF-8 sequences, CRLF pairs or events.
#[derive(Debug, Default)]
pub struct SseDecoder {
    buffer: Vec<u8>,
    event_type: Option<String>,
    data: String,
    has_data: bool,
    id: Option<String>,
    /// The previous line ended in a bare CR; a leading LF in the next chunk belongs to that CRLF.
    skip_lf: bool,
}

impl SseDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed bytes and return every event completed by a blank line.
    /// Incomplete lines and unterminated events stay buffered.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        while let Some(line) = self.next_line() {
            self.process_line(&line, &mut events);
        }
        events
    }

    /// Lenient end-of-stream flush: returns a final event whose terminating blank line was omitted.
    /// The DeepSeek adapter never calls this; a stream must end with a complete `message_stop` frame.
    pub fn finish(&mut self) -> Option<SseEvent> {
        self.skip_lf = false;
        let rest = std::mem::take(&mut self.buffer);
        if !rest.is_empty() {
            let mut ignored = Vec::new();
            self.process_line(&rest, &mut ignored);
        }
        let event = self.has_data.then(|| SseEvent {
            event: self.event_type.take(),
            data: self.take_data(),
            id: self.id.take(),
        });
        self.event_type = None;
        self.id = None;
        self.has_data = false;
        self.data.clear();
        event
    }

    fn next_line(&mut self) -> Option<Vec<u8>> {
        if self.skip_lf {
            if self.buffer.is_empty() {
                return None;
            }
            self.skip_lf = false;
            if self.buffer[0] == b'\n' {
                self.buffer.drain(..1);
            }
        }
        let pos = self
            .buffer
            .iter()
            .position(|b| *b == b'\n' || *b == b'\r')?;
        let mut consume = pos + 1;
        if self.buffer[pos] == b'\r' {
            if pos + 1 < self.buffer.len() {
                if self.buffer[pos + 1] == b'\n' {
                    consume += 1;
                }
            } else {
                self.skip_lf = true;
            }
        }
        let line = self.buffer[..pos].to_vec();
        self.buffer.drain(..consume);
        Some(line)
    }

    fn process_line(&mut self, raw: &[u8], events: &mut Vec<SseEvent>) {
        let decoded = String::from_utf8_lossy(raw);
        // TextDecoder strips a UTF-8 BOM; tolerate it wherever it appears at the head of a line.
        let line = decoded.strip_prefix('\u{feff}').unwrap_or(&decoded);
        if line.is_empty() {
            if self.has_data {
                events.push(SseEvent {
                    event: self.event_type.take(),
                    data: self.take_data(),
                    id: self.id.take(),
                });
            }
            self.event_type = None;
            self.id = None;
            self.data.clear();
            self.has_data = false;
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((field, value)) => (field, value.strip_prefix(' ').unwrap_or(value)),
            None => (line, ""),
        };
        match field {
            "event" => self.event_type = (!value.is_empty()).then(|| value.to_owned()),
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
                self.has_data = true;
            }
            "id" if !value.contains('\0') => self.id = Some(value.to_owned()),
            _ => {}
        }
    }

    fn take_data(&mut self) -> String {
        let mut data = std::mem::take(&mut self.data);
        if data.ends_with('\n') {
            data.pop();
        }
        data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> String {
        let mut text = String::from("\u{feff}: heartbeat\r\n\r\n");
        text.push_str("event: message_start\r\n");
        text.push_str("id: 7\r\n");
        text.push_str("data: {\"type\":\"message_start\"}\r\n\r\n");
        text.push_str("event: content_block_delta\n");
        text.push_str("data: {\"text\":\"Hello ไธ–็•\\u{200b}\",\n");
        text.push_str("data: \"second line\"}\n\n");
        text.push_str(": comment between events\n\n");
        text.push_str("event: ping\ndata:\n\n");
        text.push_str("data: no-space\ndata:  leading space\n\n");
        text
    }

    fn expected() -> Vec<SseEvent> {
        vec![
            SseEvent {
                event: Some("message_start".into()),
                data: "{\"type\":\"message_start\"}".into(),
                id: Some("7".into()),
            },
            SseEvent {
                event: Some("content_block_delta".into()),
                data: "{\"text\":\"Hello ไธ–็•\\u{200b}\",\n\"second line\"}".into(),
                id: None,
            },
            SseEvent {
                event: Some("ping".into()),
                data: String::new(),
                id: None,
            },
            SseEvent {
                event: None,
                data: "no-space\n leading space".into(),
                id: None,
            },
        ]
    }

    #[test]
    fn decodes_multiple_events_and_multiline_data_in_one_chunk() {
        let mut decoder = SseDecoder::new();
        assert_eq!(decoder.push(sample().as_bytes()), expected());
    }

    #[test]
    fn survives_every_single_byte_split() {
        let bytes = sample().into_bytes();
        let mut decoder = SseDecoder::new();
        let mut events = Vec::new();
        for byte in &bytes {
            events.extend(decoder.push(std::slice::from_ref(byte)));
        }
        assert_eq!(events, expected());
        assert_eq!(decoder.finish(), None);
    }

    #[test]
    fn accepts_lone_cr_and_split_crlf_line_endings() {
        let mut decoder = SseDecoder::new();
        let mut events = decoder.push(b"event: ping\rdata: a\r\rdata: b\r");
        assert_eq!(
            events,
            vec![SseEvent {
                event: Some("ping".into()),
                data: "a".into(),
                id: None
            }]
        );
        // CRLF split across chunks: the LF after CR must not become an empty line of its own.
        events = decoder.push(b"\ndata: c\n");
        assert!(events.is_empty());
        events = decoder.push(b"\n");
        assert_eq!(
            events,
            vec![SseEvent {
                event: None,
                data: "b\nc".into(),
                id: None
            }]
        );
        assert!(decoder.push(b"\r").is_empty());
        assert!(decoder.push(b"\ndata: d\r").is_empty());
        events = decoder.push(b"\n\r\n");
        assert_eq!(
            events,
            vec![SseEvent {
                event: None,
                data: "d".into(),
                id: None
            }]
        );
    }

    #[test]
    fn empty_data_lines_and_comments_are_preserved_or_ignored() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b": only comment\n\ndata: a\n\ndata:\ndata:\n\ndata\n\n");
        assert_eq!(
            events,
            vec![
                SseEvent {
                    event: None,
                    data: "a".into(),
                    id: None
                },
                SseEvent {
                    event: None,
                    data: "\n".into(),
                    id: None
                },
                SseEvent {
                    event: None,
                    data: String::new(),
                    id: None
                },
            ]
        );
    }

    #[test]
    fn push_does_not_flush_an_unterminated_event_but_finish_does() {
        let mut decoder = SseDecoder::new();
        assert!(decoder
            .push(b"event: message_stop\ndata: {\"type\":\"message_stop\"}")
            .is_empty());
        assert_eq!(
            decoder.finish(),
            Some(SseEvent {
                event: Some("message_stop".into()),
                data: "{\"type\":\"message_stop\"}".into(),
                id: None
            })
        );
        assert_eq!(decoder.finish(), None);
    }

    #[test]
    fn invalid_utf8_does_not_stall_later_events() {
        let mut decoder = SseDecoder::new();
        let events = decoder.push(b"data: \xff\xfe\n\ndata: ok\n\n");
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].data, "ok");
    }
}
