//! Bounded newline-delimited JSON-RPC input for both stdio modes.

use super::http::MAX_BODY_BYTES;
use tokio::io::{AsyncBufRead, AsyncBufReadExt};

pub(super) enum Frame {
    Message(Vec<u8>),
    Oversize,
}

/// Partial input lives across select polls. Once a line crosses the limit, the
/// caller closes intake without waiting for another byte or parsing a prefix.
#[derive(Default)]
pub(super) struct InputFrame {
    bytes: Vec<u8>,
}

impl InputFrame {
    pub(super) async fn read(
        &mut self,
        reader: &mut (impl AsyncBufRead + Unpin),
    ) -> std::io::Result<Option<Frame>> {
        loop {
            let chunk = reader.fill_buf().await?;
            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let len = newline.unwrap_or(chunk.len());
            let last = chunk[..len].last().or_else(|| self.bytes.last());
            let limit = MAX_BODY_BYTES + usize::from(last == Some(&b'\r'));
            if self.bytes.len() + len > limit {
                return Ok(Some(Frame::Oversize));
            }
            self.bytes.extend_from_slice(&chunk[..len]);
            reader.consume(len + usize::from(newline.is_some()));
            if newline.is_some() || len == 0 {
                if newline.is_none() && self.bytes.is_empty() {
                    return Ok(None);
                }
                let mut bytes = std::mem::take(&mut self.bytes);
                if bytes.last() == Some(&b'\r') {
                    bytes.pop();
                }
                return Ok(Some(Frame::Message(bytes)));
            }
            tokio::task::consume_budget().await;
        }
    }
}
