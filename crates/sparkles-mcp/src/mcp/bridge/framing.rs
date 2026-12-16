use super::MAX_RESPONSE_BYTES;
use serde_json::Value;
use std::io::{self, Write};

/// SSE is framed in bytes so an HTTP chunk boundary can split a UTF-8 code point
/// or CRLF without changing the message.
#[derive(Default)]
pub(super) struct EventFrames {
    line: Vec<u8>,
    data: Vec<u8>,
    skip_lf: bool,
    started: bool,
}

impl EventFrames {
    pub(super) fn next(&mut self, chunk: &mut &[u8]) -> Result<Option<Value>, &'static str> {
        while !chunk.is_empty() {
            if std::mem::take(&mut self.skip_lf) && chunk[0] == b'\n' {
                *chunk = &chunk[1..];
                continue;
            }
            let end = chunk.iter().position(|byte| matches!(byte, b'\r' | b'\n'));
            let len = end.unwrap_or(chunk.len());
            let bom_allowance = if self.started { 0 } else { 3 };
            if self.line.len() + len > MAX_RESPONSE_BYTES + b"data: ".len() + bom_allowance {
                return Err("upstream SSE line exceeds the bridge frame limit");
            }
            self.line.extend_from_slice(&chunk[..len]);
            let Some(end) = end else {
                *chunk = &[];
                break;
            };
            self.skip_lf = chunk[end] == b'\r';
            *chunk = &chunk[end + 1..];
            if !self.started {
                self.started = true;
                if self.line.starts_with(b"\xef\xbb\xbf") {
                    self.line.drain(..3);
                }
                if self.line.len() > MAX_RESPONSE_BYTES + b"data: ".len() {
                    return Err("upstream SSE line exceeds the bridge frame limit");
                }
            }
            if self.line.is_empty() {
                // Sparkles can prime the stream with an empty data event.
                if self.data.iter().all(u8::is_ascii_whitespace) {
                    self.data.clear();
                    continue;
                }
                let value = serde_json::from_slice(&self.data)
                    .map_err(|_| "invalid JSON in upstream SSE event")?;
                self.data.clear();
                return Ok(Some(value));
            }
            if let Some(data) = self
                .line
                .strip_prefix(b"data:")
                .or_else(|| (self.line == b"data").then_some(&[][..]))
            {
                let data = data.strip_prefix(b" ").unwrap_or(data);
                if self.data.len() + data.len() + 1 > MAX_RESPONSE_BYTES + 1 {
                    return Err("upstream SSE event exceeds the bridge frame limit");
                }
                self.data.extend_from_slice(data);
                self.data.push(b'\n');
            }
            self.line.clear();
        }
        Ok(None)
    }
}

/// Place the bound on the serializer, so normalization cannot first allocate an
/// arbitrarily large stdout frame.
pub(super) fn encode(value: &Value) -> io::Result<Vec<u8>> {
    #[derive(Default)]
    struct Bounded(Vec<u8>);

    impl Write for Bounded {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > MAX_RESPONSE_BYTES - self.0.len() {
                return Err(io::Error::other(
                    "MCP stdout frame exceeds the bridge limit",
                ));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut bytes = Bounded::default();
    serde_json::to_writer(&mut bytes, value)?;
    Ok(bytes.0)
}
