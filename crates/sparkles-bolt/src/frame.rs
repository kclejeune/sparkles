//! Messages as sequences of chunks (spec F29 §2.5).

use crate::packstream::Sink;

/// The most bytes of one chunk.
pub const MAX_CHUNK: usize = 0xFFFF;

/// The bytes a [`Chunks`] gathers before it hands them on.
const PIECE: usize = 64 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Message(Vec<u8>),
    /// an empty chunk between two messages
    KeepAlive,
}

/// The chunks of a message are longer than the limit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TooLong;

/// Joins chunks into messages. It holds the bytes that have arrived and allocates nothing
/// for those that a chunk only announces.
#[derive(Debug, Default)]
pub struct Dechunker {
    message: Vec<u8>,
    /// the first byte of a chunk's length
    half: Option<u8>,
    /// the bytes left of the chunk in hand
    left: usize,
    /// whether a chunk of the message in hand has arrived
    started: bool,
}

impl Dechunker {
    /// Read from `input` up to the end of one event and leave the rest. `None` means that
    /// the input is used up.
    pub fn next(&mut self, input: &mut &[u8], limit: usize) -> Result<Option<Event>, TooLong> {
        loop {
            if self.left > 0 {
                let n = self.left.min(input.len());
                if n == 0 {
                    return Ok(None);
                }
                let need = self.message.len() + n;
                if need > self.message.capacity() {
                    // the buffer grows by doubling, but not beyond the longest message
                    let room = self.message.capacity().saturating_mul(2);
                    let room = room.min(limit).max(need);
                    self.message.reserve_exact(room - self.message.len());
                }
                self.message.extend_from_slice(&input[..n]);
                *input = &input[n..];
                self.left -= n;
                continue;
            }
            let Some((&byte, rest)) = input.split_first() else {
                return Ok(None);
            };
            *input = rest;
            let Some(high) = self.half.take() else {
                self.half = Some(byte);
                continue;
            };
            let size = usize::from(u16::from_be_bytes([high, byte]));
            if size > 0 {
                if self.message.len() + size > limit {
                    return Err(TooLong);
                }
                self.left = size;
                self.started = true;
            } else if self.started {
                self.started = false;
                let mut message = std::mem::take(&mut self.message);
                message.shrink_to_fit();
                return Ok(Some(Event::Message(message)));
            } else {
                return Ok(Some(Event::KeepAlive));
            }
        }
    }

    /// Whether a message has begun and not ended.
    pub fn partial(&self) -> bool {
        self.started || self.half.is_some()
    }

    /// The bytes held of the message in hand.
    pub fn held(&self) -> usize {
        self.message.capacity()
    }
}

/// The bytes of a message of `body` bytes with its chunk headers and its end.
pub fn framed(body: u64) -> u64 {
    body + 2 * body.div_ceil(MAX_CHUNK as u64) + 2
}

/// Writes messages as chunks and hands them on in pieces of about 64 KiB, so that a
/// message of any size takes no more memory than that.
pub struct Chunks<F: FnMut(Vec<u8>, bool)> {
    out: Vec<u8>,
    /// where the length of the open chunk goes
    open: Option<usize>,
    /// takes a piece and whether it ends with a message
    send: F,
}

impl<F: FnMut(Vec<u8>, bool)> Chunks<F> {
    pub fn new(send: F) -> Chunks<F> {
        Chunks {
            out: Vec::new(),
            open: None,
            send,
        }
    }

    fn close(&mut self) {
        if let Some(at) = self.open.take() {
            let size = (self.out.len() - at - 2) as u16;
            self.out[at..at + 2].copy_from_slice(&size.to_be_bytes());
        }
    }

    /// End the message in hand.
    pub fn end(&mut self) {
        self.close();
        self.out.extend_from_slice(&[0, 0]);
        if self.out.len() >= PIECE {
            self.flush();
        }
    }

    /// The bytes gathered and not handed on.
    pub fn held(&self) -> usize {
        self.out.len()
    }

    /// Hand on what is gathered. Call it between messages.
    pub fn flush(&mut self) {
        if !self.out.is_empty() {
            (self.send)(std::mem::take(&mut self.out), true);
        }
    }
}

impl<F: FnMut(Vec<u8>, bool)> Sink for Chunks<F> {
    fn put(&mut self, mut bytes: &[u8]) {
        while !bytes.is_empty() {
            let at = match self.open {
                Some(at) => at,
                None => {
                    let at = self.out.len();
                    self.out.extend_from_slice(&[0, 0]);
                    self.open = Some(at);
                    at
                }
            };
            let room = MAX_CHUNK - (self.out.len() - at - 2);
            let n = room.min(bytes.len());
            self.out.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
            if n == room {
                self.close();
                if self.out.len() >= PIECE {
                    (self.send)(std::mem::take(&mut self.out), false);
                }
            }
        }
    }
}

/// One message as chunks.
pub fn chunked(write: impl FnOnce(&mut dyn FnMut(&[u8]))) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut chunks = Chunks::new(|piece, _| {
            if out.is_empty() {
                out = piece;
            } else {
                out.extend_from_slice(&piece);
            }
        });
        write(&mut |bytes| chunks.put(bytes));
        chunks.end();
        chunks.flush();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: usize = 1 << 20;

    proptest::proptest! {
        #[test]
        fn protocol_limits_split_message_at_its_byte_ceiling(
            first in 1u16..=1024, second in 1u16..=1024,
        ) {
            let limit = usize::from(first) + usize::from(second);
            let mut prefix = first.to_be_bytes().to_vec();
            prefix.resize(prefix.len() + usize::from(first), 7);
            prefix.extend(second.to_be_bytes());
            let mut d = Dechunker::default();
            assert_eq!(d.next(&mut prefix.as_slice(), limit - 1), Err(TooLong));
            assert_eq!(d.held(), usize::from(first));

            let mut d = Dechunker::default();
            assert_eq!(d.next(&mut prefix.as_slice(), limit), Ok(None));
            assert!(d.partial());
            let mut tail = vec![7; usize::from(second)];
            tail.extend([0, 0]);
            assert_eq!(d.next(&mut tail.as_slice(), limit), Ok(Some(Event::Message(vec![7; limit]))));
            assert!(!d.partial());
            assert_eq!(d.held(), 0);
        }
    }

    fn all(bytes: &[u8], step: usize) -> Vec<Event> {
        let mut d = Dechunker::default();
        let mut out = Vec::new();
        for mut part in bytes.chunks(step) {
            while let Some(e) = d.next(&mut part, LIMIT).unwrap() {
                out.push(e);
            }
        }
        assert!(!d.partial());
        out
    }

    #[test]
    fn chunks_become_messages_however_they_arrive() {
        // the documented example: one message in two chunks, a keep-alive, one in one
        let bytes = [
            0, 2, 1, 2, 0, 3, 3, 4, 5, 0, 0, // a message
            0, 0, // a keep-alive
            0, 1, 6, 0, 0,
        ];
        let want = [
            Event::Message(vec![1, 2, 3, 4, 5]),
            Event::KeepAlive,
            Event::Message(vec![6]),
        ];
        for step in 1..=bytes.len() {
            assert_eq!(all(&bytes, step), want, "{step}");
        }
    }

    #[test]
    fn a_message_longer_than_the_limit_is_refused_before_it_arrives() {
        let mut d = Dechunker::default();
        assert_eq!(d.next(&mut &[0, 11][..], 10), Err(TooLong));
        let mut d = Dechunker::default();
        let mut input = &[0, 6, 1, 2, 3, 4, 5, 6, 0, 5][..];
        assert_eq!(d.next(&mut input, 10), Err(TooLong));
        // an announced chunk allocates nothing
        let mut d = Dechunker::default();
        assert_eq!(d.next(&mut &[0xFF, 0xFF, 1][..], LIMIT), Ok(None));
        assert!(d.partial() && d.held() < 64);
    }

    /// The buffer of a message is never longer than the limit, and keeps no spare room.
    #[test]
    fn a_buffer_grows_up_to_the_limit() {
        let size = 50_000;
        let bytes = chunked(|put| put(&vec![7; size]));
        let limit = size + 1;
        let mut d = Dechunker::default();
        let mut done = None;
        for mut part in bytes.chunks(777) {
            while let Some(e) = d.next(&mut part, limit).unwrap() {
                done = Some(e);
            }
            assert!(d.held() <= limit, "{}", d.held());
        }
        let Some(Event::Message(m)) = done else {
            panic!()
        };
        assert_eq!((m.len(), m.capacity()), (size, size));
    }

    #[test]
    fn long_messages_leave_in_pieces_and_come_back() {
        for size in [
            0,
            1,
            MAX_CHUNK - 1,
            MAX_CHUNK,
            MAX_CHUNK + 1,
            2 * MAX_CHUNK,
            300_000,
        ] {
            let message: Vec<u8> = (0..size).map(|i| i as u8).collect();
            let mut pieces = Vec::new();
            let mut chunks = Chunks::new(|p, whole| pieces.push((p, whole)));
            for part in message.chunks(777) {
                chunks.put(part);
            }
            chunks.end();
            chunks.put(&[9]);
            chunks.end();
            chunks.flush();
            assert!(pieces.iter().all(|(p, _)| p.len() <= 2 * PIECE + 16));
            assert!(pieces.last().unwrap().1);
            let bytes = pieces.concat_pieces();
            let sizes = framed(size as u64) + framed(1);
            assert_eq!(bytes.len() as u64, sizes, "{size}");
            let want = if size == 0 {
                vec![Event::KeepAlive, Event::Message(vec![9])]
            } else {
                vec![Event::Message(message), Event::Message(vec![9])]
            };
            assert_eq!(all(&bytes, 1000), want, "{size}");
        }
    }

    trait Concat {
        fn concat_pieces(&self) -> Vec<u8>;
    }

    impl Concat for Vec<(Vec<u8>, bool)> {
        fn concat_pieces(&self) -> Vec<u8> {
            self.iter().flat_map(|(p, _)| p.iter().copied()).collect()
        }
    }
}
