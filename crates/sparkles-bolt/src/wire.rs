//! The bytes of a connection: those of the socket, or the payloads of the binary frames
//! of a WebSocket (spec F29 §2.3).

use std::io::Cursor;
use tungstenite::http::{HeaderMap, StatusCode};
use tungstenite::protocol::frame::FrameHeader;
use tungstenite::protocol::frame::coding::{Control, Data, OpCode};

/// The most bytes of the request that opens a WebSocket.
pub const MAX_HEADERS: usize = 8 * 1024;

/// The longest header of a frame.
const FRAME_HEADER: usize = 14;

/// The most bytes that a control frame carries.
const MAX_CONTROL: u64 = 125;

/// Why the connection cannot go on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Broken {
    /// the peer closed the WebSocket
    Closed,
    /// a frame that a client must not send, such as a text frame
    Frame,
}

/// Turns what the socket delivers into the byte stream of Bolt.
#[derive(Debug)]
pub enum Inbound {
    Raw,
    WebSocket(Frames),
}

#[derive(Debug, Default)]
pub struct Frames {
    header: Vec<u8>,
    /// the bytes left of the frame in hand, with its mask
    payload: Option<Payload>,
    /// whether a message has begun and its last frame has not come
    fragmented: bool,
    /// the payload of the control frame in hand
    control: Vec<u8>,
}

#[derive(Debug)]
struct Payload {
    left: u64,
    mask: [u8; 4],
    at: usize,
    control: Option<Control>,
}

impl Inbound {
    /// Add the Bolt bytes in `input` to `out`. The answer to a ping goes to `pong`, which
    /// holds the latest only.
    pub fn push(
        &mut self,
        input: &[u8],
        out: &mut Vec<u8>,
        pong: &mut Option<Vec<u8>>,
    ) -> Result<(), Broken> {
        match self {
            Inbound::Raw => {
                out.extend_from_slice(input);
                Ok(())
            }
            Inbound::WebSocket(f) => f.push(input, out, pong),
        }
    }

    /// Whether a frame has begun and not ended.
    pub fn partial(&self) -> bool {
        match self {
            Inbound::Raw => false,
            Inbound::WebSocket(f) => f.payload.is_some() || !f.header.is_empty(),
        }
    }
}

impl Frames {
    fn push(
        &mut self,
        mut input: &[u8],
        out: &mut Vec<u8>,
        pong: &mut Option<Vec<u8>>,
    ) -> Result<(), Broken> {
        loop {
            if let Some(p) = &mut self.payload {
                let n = usize::try_from(p.left)
                    .unwrap_or(usize::MAX)
                    .min(input.len());
                let target = if p.control.is_some() {
                    &mut self.control
                } else {
                    &mut *out
                };
                target.extend(
                    input[..n]
                        .iter()
                        .enumerate()
                        .map(|(i, b)| b ^ p.mask[(p.at + i) % 4]),
                );
                p.at = (p.at + n) % 4;
                p.left -= n as u64;
                input = &input[n..];
                if p.left > 0 {
                    return Ok(());
                }
                let done = p.control;
                self.payload = None;
                match done {
                    Some(Control::Ping) => *pong = Some(std::mem::take(&mut self.control)),
                    Some(Control::Close) => return Err(Broken::Closed),
                    _ => self.control.clear(),
                }
                continue;
            }
            // one byte at a time, so that nothing of the payload is taken
            let Some((&byte, rest)) = input.split_first() else {
                return Ok(());
            };
            input = rest;
            self.header.push(byte);
            if self.header.len() < 2 {
                continue;
            }
            let parsed =
                FrameHeader::parse(&mut Cursor::new(&self.header)).map_err(|_| Broken::Frame)?;
            let Some((h, left)) = parsed else {
                if self.header.len() >= FRAME_HEADER {
                    return Err(Broken::Frame);
                }
                continue;
            };
            self.header.clear();
            // a client masks every frame, and no extension was agreed on
            let Some(mask) = h.mask else {
                return Err(Broken::Frame);
            };
            if h.rsv1 || h.rsv2 || h.rsv3 {
                return Err(Broken::Frame);
            }
            let control = match h.opcode {
                OpCode::Data(d) => {
                    let starts = match d {
                        Data::Binary => true,
                        Data::Continue => false,
                        _ => return Err(Broken::Frame),
                    };
                    if starts == self.fragmented {
                        return Err(Broken::Frame);
                    }
                    self.fragmented = !h.is_final;
                    None
                }
                OpCode::Control(Control::Reserved(_)) => return Err(Broken::Frame),
                OpCode::Control(c) => {
                    if !h.is_final || left > MAX_CONTROL {
                        return Err(Broken::Frame);
                    }
                    Some(c)
                }
            };
            self.payload = Some(Payload {
                left,
                mask,
                at: 0,
                control,
            });
        }
    }
}

fn frame(opcode: OpCode, payload: &[u8], out: &mut Vec<u8>) {
    let header = FrameHeader {
        is_final: true,
        rsv1: false,
        rsv2: false,
        rsv3: false,
        opcode,
        mask: None,
    };
    // writing to a vector does not fail
    let _ = header.format(payload.len() as u64, out);
    out.extend_from_slice(payload);
}

/// The binary frame of these bytes.
pub fn binary(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + FRAME_HEADER);
    frame(OpCode::Data(Data::Binary), payload, &mut out);
    out
}

pub fn pong(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    frame(OpCode::Control(Control::Pong), payload, &mut out);
    out
}

pub fn close() -> Vec<u8> {
    let mut out = Vec::new();
    frame(OpCode::Control(Control::Close), &[], &mut out);
    out
}

/// The answer to an HTTP request on the Bolt port.
pub struct Answer {
    pub bytes: Vec<u8>,
    /// whether the connection goes on as a WebSocket
    pub upgraded: bool,
}

fn refuse(status: StatusCode) -> Answer {
    Answer {
        bytes: format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n")
            .into_bytes(),
        upgraded: false,
    }
}

/// Answer a request whose headers are complete. `check` refuses a host or an origin.
pub fn upgrade(request: &[u8], check: impl FnOnce(&HeaderMap) -> Result<(), StatusCode>) -> Answer {
    use tungstenite::handshake::machine::TryParse;
    use tungstenite::handshake::server::{Request, create_response, write_response};
    let Ok(Some((_, request))) = Request::try_parse(request) else {
        return refuse(StatusCode::BAD_REQUEST);
    };
    if let Err(status) = check(request.headers()) {
        return refuse(status);
    }
    let mut bytes = Vec::new();
    match create_response(&request).and_then(|r| write_response(&mut bytes, &r)) {
        Ok(()) => Answer {
            bytes,
            upgraded: true,
        },
        Err(_) => refuse(StatusCode::BAD_REQUEST),
    }
}

/// Where the headers of a request end, if they are complete.
pub fn headers_end(bytes: &[u8]) -> Option<usize> {
    bytes
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASK: [u8; 4] = [1, 2, 3, 4];

    fn masked(first: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![first];
        if payload.len() < 126 {
            out.push(0x80 | payload.len() as u8);
        } else {
            out.push(0x80 | 126);
            out.extend((payload.len() as u16).to_be_bytes());
        }
        out.extend(MASK);
        out.extend(payload.iter().enumerate().map(|(i, b)| b ^ MASK[i % 4]));
        out
    }

    type Read = (Vec<u8>, Option<Vec<u8>>, Result<(), Broken>);

    fn read(bytes: &[u8], step: usize) -> Read {
        let mut wire = Inbound::WebSocket(Frames::default());
        let (mut out, mut pong) = (Vec::new(), None);
        for part in bytes.chunks(step) {
            if let Err(e) = wire.push(part, &mut out, &mut pong) {
                return (out, pong, Err(e));
            }
        }
        assert!(!wire.partial());
        (out, pong, Ok(()))
    }

    #[test]
    fn frames_form_one_stream() {
        let long: Vec<u8> = (0..300).map(|i| i as u8).collect();
        let bytes = [
            masked(0x02, b"ab"),
            masked(0x89, b"ping"),
            masked(0x00, b""),
            masked(0x80, b"cde"),
            masked(0x8A, b"unasked"),
            masked(0x82, &long),
        ]
        .concat();
        let want = [&b"abcde"[..], &long].concat();
        for step in 1..20 {
            let (out, pong, end) = read(&bytes, step);
            assert_eq!((out, end), (want.clone(), Ok(())));
            assert_eq!(pong.as_deref(), Some(&b"ping"[..]));
        }
    }

    #[test]
    fn a_client_cannot_send_other_frames() {
        let unmasked = binary(b"x");
        for (bytes, why) in [
            (masked(0x81, b"text"), Broken::Frame),
            (masked(0x80, b"no start"), Broken::Frame),
            (
                [masked(0x02, b"a"), masked(0x82, b"b")].concat(),
                Broken::Frame,
            ),
            (masked(0xC2, b"compressed"), Broken::Frame),
            (masked(0x09, b"part of a ping"), Broken::Frame),
            (masked(0x89, &[0; 126]), Broken::Frame),
            (masked(0x83, b"reserved"), Broken::Frame),
            (masked(0x8B, b"reserved"), Broken::Frame),
            (unmasked, Broken::Frame),
            (masked(0x88, b""), Broken::Closed),
        ] {
            assert_eq!(read(&bytes, 3).2, Err(why), "{bytes:?}");
        }
    }

    /// A frame may announce any length, and nothing is allocated for it.
    #[test]
    fn an_announced_length_is_not_allocated() {
        let mut wire = Inbound::WebSocket(Frames::default());
        let mut bytes = vec![0x82, 0x80 | 127];
        bytes.extend((1u64 << 40).to_be_bytes());
        bytes.extend(MASK);
        bytes.push(b'x');
        let (mut out, mut pong) = (Vec::new(), None);
        wire.push(&bytes, &mut out, &mut pong).unwrap();
        assert!(wire.partial() && out.len() == 1 && out.capacity() < 64);
    }

    #[test]
    fn an_upgrade_is_checked() {
        let request = "GET / HTTP/1.1\r\nHost: localhost:7687\r\nUpgrade: websocket\r\n\
                       Connection: keep-alive, Upgrade\r\nSec-WebSocket-Version: 13\r\n\
                       Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nOrigin: http://a\r\n\r\n";
        assert_eq!(headers_end(request.as_bytes()), Some(request.len()));
        let ok = upgrade(request.as_bytes(), |h| {
            assert_eq!(h["host"], "localhost:7687");
            Ok(())
        });
        let text = String::from_utf8(ok.bytes).unwrap();
        // the example of RFC 6455
        assert!(ok.upgraded && text.starts_with("HTTP/1.1 101"), "{text}");
        assert!(
            text.to_lowercase()
                .contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo=")
        );
        let refused = upgrade(request.as_bytes(), |_| Err(StatusCode::FORBIDDEN));
        assert!(!refused.upgraded && refused.bytes.starts_with(b"HTTP/1.1 403"));
        let plain = upgrade(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n", |_| Ok(()));
        assert!(!plain.upgraded && plain.bytes.starts_with(b"HTTP/1.1 400"));
    }
}
