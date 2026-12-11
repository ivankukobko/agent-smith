//! A minimal Server-Sent Events parser that tolerates arbitrary chunk boundaries.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SseEvent {
    pub event: Option<String>,
    pub data: String,
}

/// Maximum bytes buffered for a single incomplete SSE line/event (32 MiB).
pub const MAX_SSE_BUFFER_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Default)]
pub struct SseParser {
    buf: Vec<u8>,
    event: Option<String>,
    data: Vec<String>,
    data_bytes: usize,
    started: bool,
}

impl SseParser {
    /// Feeds bytes; returns every event completed by them, or an error if an event exceeds [`MAX_SSE_BUFFER_BYTES`].
    pub fn try_push(&mut self, chunk: &[u8]) -> Result<Vec<SseEvent>, &'static str> {
        if self.buf.len().saturating_add(chunk.len()) > MAX_SSE_BUFFER_BYTES {
            return Err("SSE stream line exceeded 32 MiB buffer limit");
        }
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        let mut cursor = 0usize;
        while let Some(rel) = self.buf[cursor..].iter().position(|&b| b == b'\n') {
            let end = cursor + rel;
            let mut slice = &self.buf[cursor..end];
            if slice.last() == Some(&b'\r') {
                slice = &slice[..slice.len() - 1];
            }
            if !self.started {
                self.started = true;
                if slice.starts_with(&[0xEF, 0xBB, 0xBF]) {
                    slice = &slice[3..];
                }
            }
            let line = String::from_utf8_lossy(slice).into_owned();
            cursor = end + 1;
            self.line(&line, &mut out)?;
        }
        if cursor > 0 {
            self.buf.drain(..cursor);
        }
        Ok(out)
    }

    /// Feeds bytes; returns every event completed by them.
    pub fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.try_push(chunk).unwrap_or_default()
    }

    /// Flushes a final event not followed by a blank line.
    pub fn finish(&mut self) -> Option<SseEvent> {
        if !self.buf.is_empty() {
            let raw = std::mem::take(&mut self.buf);
            let mut slice = raw.as_slice();
            if slice.last() == Some(&b'\r') {
                slice = &slice[..slice.len() - 1];
            }
            if !self.started {
                self.started = true;
                if slice.starts_with(&[0xEF, 0xBB, 0xBF]) {
                    slice = &slice[3..];
                }
            }
            let rest = String::from_utf8_lossy(slice).into_owned();
            let mut out = Vec::new();
            let _ = self.line(&rest, &mut out);
            if let Some(ev) = out.pop() {
                return Some(ev);
            }
        }
        self.dispatch()
    }

    fn line(&mut self, line: &str, out: &mut Vec<SseEvent>) -> Result<(), &'static str> {
        if line.is_empty() {
            out.extend(self.dispatch());
            return Ok(());
        }
        if line.starts_with(':') {
            return Ok(()); // comment / keep-alive
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = Some(value.to_owned()),
            "data" => {
                self.data_bytes = self.data_bytes.saturating_add(value.len());
                if self.data_bytes > MAX_SSE_BUFFER_BYTES {
                    return Err("SSE event data exceeded 32 MiB buffer limit");
                }
                self.data.push(value.to_owned());
            }
            _ => {}
        }
        Ok(())
    }

    fn dispatch(&mut self) -> Option<SseEvent> {
        let event = self.event.take();
        self.data_bytes = 0;
        if self.data.is_empty() {
            return None;
        }
        Some(SseEvent {
            event,
            data: std::mem::take(&mut self.data).join("\n"),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STREAM: &str = ": keep-alive\r\nevent: a\r\ndata: {\"x\":1}\r\n\r\ndata: line1\ndata: line2\n\ndata: [DONE]\n\n";

    fn collect(chunks: &[&[u8]]) -> Vec<SseEvent> {
        let mut p = SseParser::default();
        let mut out: Vec<SseEvent> = chunks.iter().flat_map(|c| p.push(c)).collect();
        out.extend(p.finish());
        out
    }

    #[test]
    fn parses_regardless_of_chunking() {
        let whole = collect(&[STREAM.as_bytes()]);
        assert_eq!(
            whole,
            vec![
                SseEvent {
                    event: Some("a".into()),
                    data: "{\"x\":1}".into()
                },
                SseEvent {
                    event: None,
                    data: "line1\nline2".into()
                },
                SseEvent {
                    event: None,
                    data: "[DONE]".into()
                },
            ]
        );
        for size in 1..8 {
            let chunks: Vec<&[u8]> = STREAM.as_bytes().chunks(size).collect();
            assert_eq!(collect(&chunks), whole, "chunk size {size}");
        }
    }

    #[test]
    fn flushes_unterminated_event() {
        assert_eq!(
            collect(&[b"data: tail"]),
            vec![SseEvent {
                event: None,
                data: "tail".into()
            }]
        );
        assert_eq!(
            collect(&[b"data: x\n"]),
            vec![SseEvent {
                event: None,
                data: "x".into()
            }]
        );
    }
}
