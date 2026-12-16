//! Validate the prefix for newest-first paging without retaining record bodies.
//! Only the selected changes are later decoded into owned terms.
use super::*;

pub(super) struct Structure {
    pub first: u64,
    pub last: u64,
    pub changes: bool,
    pub next: u64,
}

struct Frame<'a, C> {
    file: &'a File,
    control: &'a C,
    offset: u64,
    end: u64,
    crc: flate2::Crc,
    buf: [u8; 4096],
    pos: usize,
    len: usize,
}

impl<C: Control> Frame<'_, C> {
    fn remaining(&self) -> u64 {
        self.end - self.offset + (self.len - self.pos) as u64
    }

    fn refill(&mut self) -> Result<()> {
        self.control.check(0)?;
        self.len = (self.end - self.offset).min(self.buf.len() as u64) as usize;
        self.pos = 0;
        let chunk = &mut self.buf[..self.len];
        read_exact_at_with(self.file, chunk, self.offset, self.control)?;
        self.crc.update(chunk);
        self.offset += self.len as u64;
        Ok(())
    }

    fn byte(&mut self) -> Result<Option<u8>> {
        if self.pos == self.len {
            if self.offset == self.end {
                return Ok(None);
            }
            self.refill()?;
        }
        self.pos += 1;
        Ok(Some(self.buf[self.pos - 1]))
    }

    fn word(&mut self) -> Result<Option<u64>> {
        let mut bytes = [0; 8];
        for b in &mut bytes {
            let Some(value) = self.byte()? else {
                return Ok(None);
            };
            *b = value;
        }
        Ok(Some(u64::from_le_bytes(bytes)))
    }

    fn varint(&mut self) -> Result<Option<u64>> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let Some(b) = self.byte()? else {
                return Ok(None);
            };
            value |= u64::from(b & 127) << shift;
            if b < 128 {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    fn payload(&mut self, text: bool) -> Result<bool> {
        let Some(mut n) = self.varint()? else {
            return Ok(false);
        };
        if n > self.remaining() {
            return Ok(false);
        }
        while n > 0 {
            if self.pos == self.len {
                self.refill()?;
            }
            let take = n.min((self.len - self.pos) as u64) as usize;
            let chunk = &self.buf[self.pos..self.pos + take];
            if text && let Err(err) = std::str::from_utf8(chunk) {
                if err.error_len().is_some() {
                    return Ok(false);
                }
                // A scalar straddles the refill. Consume just that scalar
                // before resuming chunked validation.
                self.pos += err.valid_up_to();
                n -= err.valid_up_to() as u64;
                let mut scalar = [0; 4];
                let width = self.buf[self.pos].leading_ones() as usize;
                if !(2..=4).contains(&width) || n < width as u64 {
                    return Ok(false);
                }
                for b in &mut scalar[..width] {
                    *b = self.byte()?.expect("payload fits in frame");
                }
                if std::str::from_utf8(&scalar[..width]).is_err() {
                    return Ok(false);
                }
                n -= width as u64;
            } else {
                self.pos += take;
                n -= take as u64;
            }
        }
        Ok(true)
    }
}

impl CapturedSegment {
    pub(super) fn structure<C: Control>(&self, at: u64, control: &C) -> Result<Option<Structure>> {
        if self.extent.saturating_sub(at) < 8 {
            return Ok(None);
        }
        let mut header = [0; 8];
        read_exact_at_with(&self.file, &mut header, at, control)?;
        let len = u32::from_le_bytes(header[..4].try_into().unwrap()) as u64;
        let crc = u32::from_le_bytes(header[4..].try_into().unwrap());
        if len == 0 || len > self.extent - at - 8 {
            return Ok(None);
        }
        let next = at + 8 + len;
        let mut f = Frame {
            file: &self.file,
            control,
            offset: at + 8,
            end: next,
            crc: flate2::Crc::new(),
            buf: [0; 4096],
            pos: 0,
            len: 0,
        };
        macro_rules! field {
            ($value:expr) => {{
                let Some(value) = $value? else {
                    return Ok(None);
                };
                value
            }};
        }
        let kind = field!(f.byte());
        let last = field!(f.word());
        let first = match kind {
            REC_GAP => field!(f.word()),
            REC_CHANGES | REC_SUMMARY => {
                field!(f.word()); // timestamp
                field!(f.byte()); // commit kind
                field!(f.byte()); // flags
                field!(f.varint()); // inserted
                field!(f.varint()); // deleted
                if !f.payload(true)? || !f.payload(true)? {
                    return Ok(None);
                }
                if kind == REC_CHANGES {
                    let terms = field!(f.varint());
                    for _ in 0..terms {
                        if !f.payload(false)? {
                            return Ok(None);
                        }
                    }
                    let count = field!(f.varint());
                    for _ in 0..count {
                        field!(f.byte());
                        for _ in 0..4 {
                            if field!(f.varint()) >= terms {
                                return Ok(None);
                            }
                        }
                    }
                }
                last
            }
            _ => return Ok(None),
        };
        control.check(0)?;
        Ok(
            (first <= last && f.remaining() == 0 && f.crc.sum() == crc).then_some(Structure {
                first,
                last,
                changes: kind == REC_CHANGES,
                next,
            }),
        )
    }
}
