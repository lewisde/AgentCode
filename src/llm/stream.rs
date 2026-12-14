//! Minimal SSE parser and tool-call accumulator for chat streaming.
//!
//! OpenAI-compatible servers send one JSON object per `data:` line, then a
//! final `data: [DONE]`. Tool calls arrive in fragments: the first carries the
//! id and name, later ones append argument text.

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StreamChunk {
    #[serde(default)]
    pub choices: Vec<StreamChoice>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct StreamChoice {
    #[serde(default)]
    pub delta: StreamDelta,
    #[serde(default)]
    pub finish_reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct StreamDelta {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<StreamToolCall>>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct StreamToolCall {
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub function: Option<StreamFunctionDelta>,
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
pub struct StreamFunctionDelta {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub arguments: Option<String>,
}

/// One line's worth of SSE input, after parsing.
#[derive(Debug, Clone, PartialEq)]
pub enum SseEvent {
    Chunk(StreamChunk),
    Done,
    /// A `data:` line that wasn't JSON. Callers may continue the stream.
    Malformed(String),
}

/// Incremental SSE reader. Feed it byte chunks as they arrive from the network.
#[derive(Debug, Default)]
pub struct SseParser {
    buffer: Vec<u8>,
    done: bool,
}

const MAX_SSE_LINE_BYTES: usize = 1024 * 1024;
const MAX_SSE_BUFFER_BYTES: usize = 2 * 1024 * 1024;

impl SseParser {
    /// Appends `bytes` and returns every complete event found so far.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(bytes);
        let mut events = Vec::new();
        if self.buffer.len() > MAX_SSE_BUFFER_BYTES && !self.buffer.contains(&b'\n') {
            self.buffer.clear();
            self.done = true;
            events.push(SseEvent::Malformed(
                "SSE buffer exceeded limit without a newline".into(),
            ));
            return events;
        }

        while let Some(end) = self.buffer.iter().position(|byte| *byte == b'\n') {
            // Keep any partial UTF-8 in the buffer until its line is complete.
            let line: Vec<u8> = self.buffer.drain(..=end).collect();
            if line.len() > MAX_SSE_LINE_BYTES {
                events.push(SseEvent::Malformed("SSE line too large".into()));
                continue;
            }
            let text = String::from_utf8_lossy(&line[..line.len() - 1]);
            let text = text.strip_suffix('\r').unwrap_or(&text);
            self.handle_line(text, &mut events);
            if self.done {
                self.buffer.clear();
                break;
            }
        }

        events
    }

    pub fn is_done(&self) -> bool {
        self.done
    }

    fn handle_line(&mut self, line: &str, events: &mut Vec<SseEvent>) {
        if line.is_empty() || line.starts_with(':') {
            return;
        }
        let Some(value) = line.strip_prefix("data:") else {
            return;
        };
        let value = value.trim_start();
        if value == "[DONE]" {
            self.done = true;
            events.push(SseEvent::Done);
            return;
        }
        match serde_json::from_str::<StreamChunk>(value) {
            Ok(chunk) => events.push(SseEvent::Chunk(chunk)),
            Err(err) => events.push(SseEvent::Malformed(format!("{err}: {value}"))),
        }
    }
}

/// The final text and tool calls assembled from streamed deltas.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct StreamAccumulator {
    pub text: String,
    pub tool_calls: Vec<AccumulatedToolCall>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AccumulatedToolCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

impl StreamAccumulator {
    pub fn apply(&mut self, chunk: &StreamChunk) {
        for choice in &chunk.choices {
            if let Some(content) = &choice.delta.content {
                self.text.push_str(content);
            }
            let Some(calls) = &choice.delta.tool_calls else {
                continue;
            };
            for call in calls {
                // Guard against a malformed/hostile server choosing a huge index.
                if call.index > 256 {
                    continue;
                }
                while self.tool_calls.len() <= call.index {
                    self.tool_calls.push(AccumulatedToolCall::default());
                }
                let slot = &mut self.tool_calls[call.index];
                if let Some(id) = &call.id
                    && slot.id.is_empty()
                {
                    slot.id.push_str(id);
                }
                if let Some(function) = &call.function {
                    if let Some(name) = &function.name
                        && slot.name.is_empty()
                    {
                        slot.name.push_str(name);
                    }
                    if let Some(arguments) = &function.arguments {
                        slot.arguments.push_str(arguments);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn content(text: &str) -> StreamChunk {
        StreamChunk {
            choices: vec![StreamChoice {
                delta: StreamDelta {
                    content: Some(text.into()),
                    tool_calls: None,
                },
                finish_reason: None,
            }],
        }
    }

    #[test]
    fn parses_chunks_split_across_reads_and_stops_at_done() {
        let mut parser = SseParser::default();

        assert!(
            parser
                .push(b"data: {\"choices\":[{\"delta\":{\"content\":\"Hel")
                .is_empty()
        );
        let events = parser.push(b"lo\"}}]}\n\ndata: [DONE]\n\n");

        assert_eq!(events, [SseEvent::Chunk(content("Hello")), SseEvent::Done]);
        assert!(parser.is_done());
        assert!(parser.push(b"data: ignored").is_empty());
    }

    #[test]
    fn ignores_comments_event_names_and_crlf() {
        let mut parser = SseParser::default();
        let events = parser
            .push(b": keep-alive\r\nevent: message\r\nid: 1\r\ndata: {\"choices\":[]}\r\n\r\n");
        assert_eq!(events, [SseEvent::Chunk(StreamChunk { choices: vec![] })]);
    }

    #[test]
    fn a_bad_data_line_is_reported_without_stopping_the_stream() {
        let mut parser = SseParser::default();
        let events = parser.push(b"data: not json\ndata: {\"choices\":[]}\ndata: [DONE]\n");
        assert!(matches!(&events[0], SseEvent::Malformed(message) if message.contains("expected")));
        assert_eq!(events[1], SseEvent::Chunk(StreamChunk { choices: vec![] }));
        assert_eq!(events[2], SseEvent::Done);
    }

    #[test]
    fn oversized_line_without_newline_is_rejected() {
        let mut parser = SseParser::default();
        let bytes = vec![b'a'; super::MAX_SSE_BUFFER_BYTES + 1];
        let events = parser.push(&bytes);
        assert!(
            matches!(&events[0], SseEvent::Malformed(message) if message.contains("exceeded limit"))
        );
        assert!(parser.is_done());
    }

    #[test]
    fn tool_call_fragments_are_joined_by_index() {
        let mut parser = SseParser::default();
        let mut accumulator = StreamAccumulator::default();
        let bytes = concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{\\\"pa\"}}]}}]}\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"function\":{\"arguments\":\"th\\\":\\\"a.rs\\\"}\"}}]}}]}\n",
        );
        for event in parser.push(bytes.as_bytes()) {
            if let SseEvent::Chunk(chunk) = event {
                accumulator.apply(&chunk);
            }
        }

        assert_eq!(accumulator.tool_calls.len(), 1);
        let call = &accumulator.tool_calls[0];
        assert_eq!(call.id, "call_1");
        assert_eq!(call.name, "read_file");
        assert_eq!(call.arguments, "{\"path\":\"a.rs\"}");
    }
}
