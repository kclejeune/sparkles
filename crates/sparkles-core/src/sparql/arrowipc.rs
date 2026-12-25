//! The messages of an Arrow IPC stream, for the two fixed tables of a projection export
//! (see [`super::algoexport`]).
//!
//! A stream is a schema message, any number of record batch messages and an end marker.
//! Each message is a FlatBuffers table, defined by `Message.fbs` and `Schema.fbs` of the
//! Arrow format, in a frame that gives its size, and a record batch is followed by a body
//! with the buffers of its columns. The export needs three column types, no nulls and no
//! dictionaries, so this module writes those tables itself instead of depending on an
//! Arrow implementation.

use crate::error::{Error, Result};

/// The alignment of a message and of every buffer in its body, which Arrow recommends so
/// that a reader can use the buffers in place.
const ALIGN: usize = 64;
/// The bytes before the metadata of a message: the continuation marker and the size.
const FRAME: usize = 8;
/// The most bytes that the header of a batch of three columns takes.
const BATCH_HEADER_BYTES: usize = 512;

/// The end of a stream.
pub(super) const END: [u8; 8] = [0xff, 0xff, 0xff, 0xff, 0, 0, 0, 0];

/// `MetadataVersion.V5`.
const VERSION: i16 = 4;
/// The members of the `MessageHeader` union.
const HEADER_SCHEMA: u8 = 1;
const HEADER_BATCH: u8 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Type {
    UInt32,
    Float32,
    Utf8,
}

/// A column that is never null.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Column {
    pub(super) name: &'static str,
    pub(super) ty: Type,
}

/// The value of one slot of a FlatBuffers table.
#[derive(Clone, Copy)]
enum Slot {
    /// left out, so that it has its default
    Absent,
    U8(u8),
    I16(i16),
    I32(i32),
    I64(i64),
    /// an offset to an object that is written later (see [`Flat::point`])
    Ref,
}

impl Slot {
    fn size(self) -> usize {
        match self {
            Slot::Absent => 0,
            Slot::U8(_) => 1,
            Slot::I16(_) => 2,
            Slot::I32(_) | Slot::Ref => 4,
            Slot::I64(_) => 8,
        }
    }
}

/// A FlatBuffers document in its frame, written front to back into space that its caller
/// allocated. An offset points forward, so an object is written after the table or vector
/// that refers to it. The frame is 8 bytes long, the largest alignment of a field, so a
/// position in the message is aligned as it is in the document.
///
/// The callers bound the size of a document by [`schema_bytes`] or [`BATCH_HEADER_BYTES`]
/// before they start it. Both are at most `i32::MAX`, so every offset, length and size in
/// a document fits its field.
struct Flat<'a> {
    buf: &'a mut Vec<u8>,
}

impl Flat<'_> {
    fn new(buf: &mut Vec<u8>) -> Flat<'_> {
        debug_assert!(buf.is_empty());
        buf.extend_from_slice(&[0xff; 4]);
        // the size of the metadata, and the offset of the root table
        buf.extend_from_slice(&[0; 8]);
        Flat { buf }
    }

    fn align(&mut self, to: usize) {
        self.buf.resize(self.buf.len().next_multiple_of(to), 0);
    }

    /// Make the offset at `at` point to `target`.
    fn point(&mut self, at: usize, target: usize) {
        let offset = (target - at) as u32;
        self.buf[at..at + 4].copy_from_slice(&offset.to_le_bytes());
    }

    /// Write a table whose field `i` is `slots[i]`. Returns the position of the table and
    /// of each of its fields.
    fn table<const N: usize>(&mut self, slots: [Slot; N]) -> (usize, [usize; N]) {
        let vtable = self.buf.len();
        let vtable_bytes = 4 + 2 * N;
        // a table on 8 bytes, so that the offsets of its fields decide their alignment
        let table = (vtable + vtable_bytes).next_multiple_of(8);
        // a field that is left out has the offset 0 from the table
        let mut at = [table; N];
        let mut end = table + 4;
        for (at, slot) in at.iter_mut().zip(slots) {
            if slot.size() > 0 {
                *at = end.next_multiple_of(slot.size());
                end = *at + slot.size();
            }
        }
        self.buf.resize(end, 0);
        fn put(buf: &mut [u8], at: usize, bytes: &[u8]) {
            buf[at..at + bytes.len()].copy_from_slice(bytes);
        }
        put(self.buf, vtable, &(vtable_bytes as u16).to_le_bytes());
        put(self.buf, vtable + 2, &((end - table) as u16).to_le_bytes());
        for (i, at) in at.iter().enumerate() {
            let offset = (at - table) as u16;
            put(self.buf, vtable + 4 + 2 * i, &offset.to_le_bytes());
        }
        put(self.buf, table, &((table - vtable) as i32).to_le_bytes());
        for (&at, slot) in at.iter().zip(slots) {
            match slot {
                Slot::U8(v) => put(self.buf, at, &[v]),
                Slot::I16(v) => put(self.buf, at, &v.to_le_bytes()),
                Slot::I32(v) => put(self.buf, at, &v.to_le_bytes()),
                Slot::I64(v) => put(self.buf, at, &v.to_le_bytes()),
                Slot::Absent | Slot::Ref => {}
            }
        }
        self.align(4);
        (table, at)
    }

    /// A string that the offset at `from` points to.
    fn string(&mut self, from: usize, text: &str) {
        let at = self.buf.len();
        self.point(from, at);
        self.buf
            .extend_from_slice(&(text.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(text.as_bytes());
        self.buf.push(0);
        self.align(4);
    }

    /// A vector of `len` offsets that the offset at `from` points to. Returns the
    /// position of the first offset.
    fn offsets(&mut self, from: usize, len: usize) -> usize {
        let at = self.buf.len();
        self.point(from, at);
        self.buf.extend_from_slice(&(len as u32).to_le_bytes());
        self.buf.resize(at + 4 + 4 * len, 0);
        at + 4
    }

    /// A vector of structs of two 64-bit integers that the offset at `from` points to.
    fn pairs(&mut self, from: usize, len: usize, pairs: impl Iterator<Item = (i64, i64)>) {
        // the length stands right before the first struct, which is on 8 bytes
        if self.buf.len() % 8 != 4 {
            self.buf.extend_from_slice(&[0; 4]);
        }
        let at = self.buf.len();
        self.point(from, at);
        self.buf.extend_from_slice(&(len as u32).to_le_bytes());
        for (a, b) in pairs {
            self.buf.extend_from_slice(&a.to_le_bytes());
            self.buf.extend_from_slice(&b.to_le_bytes());
        }
    }

    /// The root table, a `Message`. Returns the position of its `header` offset.
    fn message(&mut self, header: u8, body: i64) -> usize {
        let (table, at) = self.table([
            Slot::I16(VERSION),
            Slot::U8(header),
            Slot::Ref,
            Slot::I64(body),
        ]);
        self.point(FRAME, table);
        at[2]
    }

    /// Pad the document so that what follows it is aligned, and write its size.
    fn finish(mut self) {
        self.align(ALIGN);
        let size = (self.buf.len() - FRAME) as u32;
        self.buf[4..FRAME].copy_from_slice(&size.to_le_bytes());
    }
}

/// An upper bound of the size of a [`schema`] of `columns` columns and of metadata whose
/// entries have a key and a value of `texts` bytes together. Fails when the message could
/// pass the signed 32-bit size that the format gives it.
pub(super) fn schema_bytes(
    columns: usize,
    texts: impl IntoIterator<Item = usize>,
) -> Result<usize> {
    let mut sum = columns.checked_mul(256);
    for text in texts {
        sum = sum.and_then(|sum| sum.checked_add(text)?.checked_add(64));
    }
    sum.and_then(|sum| sum.checked_add(512))
        .filter(|&bytes| i32::try_from(bytes).is_ok())
        .ok_or_else(|| Error::invalid("the metadata of an Arrow schema passes 2 GiB"))
}

/// Write the schema message that starts a stream to the empty `out`. It takes at most
/// [`schema_bytes`].
pub(super) fn schema(
    out: &mut Vec<u8>,
    columns: &[Column],
    metadata: &[(&str, String)],
) -> Result<()> {
    let most = schema_bytes(
        columns.len(),
        metadata.iter().map(|(k, v)| k.len() + v.len()),
    )?;
    let mut f = Flat::new(out);
    let header = f.message(HEADER_SCHEMA, 0);
    // endianness (little), fields and custom_metadata
    let (table, at) = f.table([Slot::I16(0), Slot::Ref, Slot::Ref]);
    f.point(header, table);
    let fields = f.offsets(at[1], columns.len());
    for (i, column) in columns.iter().enumerate() {
        // the member of the `Type` union
        let kind = match column.ty {
            Type::UInt32 => 2,
            Type::Float32 => 3,
            Type::Utf8 => 5,
        };
        // name, nullable, type_type, type, dictionary and children
        let (table, at) = f.table([
            Slot::Ref,
            Slot::U8(0),
            Slot::U8(kind),
            Slot::Ref,
            Slot::Absent,
            Slot::Ref,
        ]);
        f.point(fields + 4 * i, table);
        f.string(at[0], column.name);
        let ty = match column.ty {
            // bitWidth and is_signed
            Type::UInt32 => f.table([Slot::I32(32), Slot::U8(0)]).0,
            // the precision SINGLE
            Type::Float32 => f.table([Slot::I16(1)]).0,
            Type::Utf8 => f.table([]).0,
        };
        f.point(at[3], ty);
        f.offsets(at[5], 0);
    }
    let entries = f.offsets(at[2], metadata.len());
    for (i, (key, value)) in metadata.iter().enumerate() {
        let (table, at) = f.table([Slot::Ref, Slot::Ref]);
        f.point(entries + 4 * i, table);
        f.string(at[0], key);
        f.string(at[1], value);
    }
    f.finish();
    debug_assert!(out.len() <= most);
    Ok(())
}

fn too_large() -> Error {
    Error::invalid("the size of an Arrow record batch overflows")
}

/// The position after a buffer of `size` bytes at `start`, and its padding.
fn after(start: usize, size: usize) -> Result<usize> {
    size.checked_next_multiple_of(ALIGN)
        .and_then(|padded| start.checked_add(padded))
        .filter(|&end| i64::try_from(end).is_ok())
        .ok_or_else(too_large)
}

/// The bytes of the body of a record batch, with the padding after each buffer.
/// `columns` is that of [`batch`].
fn body_bytes(columns: &[&[usize]]) -> Result<usize> {
    columns
        .iter()
        .flat_map(|column| column.iter())
        .try_fold(0, |end, &size| after(end, size))
}

/// An upper bound of the size of a record batch message of at most three columns.
/// `columns` is that of [`batch`].
pub(super) fn batch_bytes(columns: &[&[usize]]) -> Result<usize> {
    body_bytes(columns)?
        .checked_add(BATCH_HEADER_BYTES)
        .ok_or_else(too_large)
}

/// Write the header of a record batch of `rows` rows to the empty `out`, and return the
/// size of the whole message. `columns` has the size in bytes of each buffer of each
/// column besides its validity bitmap, which a column without nulls leaves out. The
/// buffers follow the header in this order, each padded with [`pad`].
pub(super) fn batch(out: &mut Vec<u8>, rows: usize, columns: &[&[usize]]) -> Result<usize> {
    let body = body_bytes(columns)?;
    let rows = i64::try_from(rows).map_err(|_| too_large())?;
    let mut f = Flat::new(out);
    let header = f.message(HEADER_BATCH, body as i64);
    // length, nodes and buffers
    let (table, at) = f.table([Slot::I64(rows), Slot::Ref, Slot::Ref]);
    f.point(header, table);
    // the rows of each column and its nulls
    f.pairs(at[1], columns.len(), columns.iter().map(|_| (rows, 0)));
    let mut start = 0;
    let buffers = columns.iter().flat_map(|column| {
        // the validity bitmap has no bytes
        std::iter::once(0).chain(column.iter().copied())
    });
    f.pairs(
        at[2],
        columns.iter().map(|column| 1 + column.len()).sum(),
        buffers.map(|size| {
            let at = start;
            // `body_bytes` checked every end
            start += size.next_multiple_of(ALIGN);
            (at as i64, size as i64)
        }),
    );
    f.finish();
    debug_assert!(columns.len() > 3 || out.len() <= BATCH_HEADER_BYTES);
    out.len().checked_add(body).ok_or_else(too_large)
}

/// Pad a message whose last buffer was just written.
pub(super) fn pad(message: &mut Vec<u8>) {
    message.resize(message.len().next_multiple_of(ALIGN), 0);
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn column(name: &'static str, ty: Type) -> Column {
        Column { name, ty }
    }

    /// A message whose hex digits are `hex`, with its padding to `len` bytes left out.
    fn check(message: &[u8], len: usize, hex: &str) {
        assert_eq!(message.len(), len);
        let written: String = message[..hex.len() / 2]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        assert_eq!(written, hex);
        assert!(message[hex.len() / 2..].iter().all(|&b| b == 0));
    }

    /// The message, written without more space than its bound.
    fn schema_of(columns: &[Column], metadata: &[(&str, String)]) -> Vec<u8> {
        let texts = metadata.iter().map(|(k, v)| k.len() + v.len());
        let bound = schema_bytes(columns.len(), texts).unwrap();
        let mut message = Vec::with_capacity(bound);
        let space = message.as_ptr();
        schema(&mut message, columns, metadata).unwrap();
        assert!(message.len() <= bound);
        assert_eq!(message.as_ptr(), space);
        message
    }

    // The bytes below were read back with pyarrow: the schemas with their fields, their
    // nullability and their metadata, and the batch with a body.
    #[test]
    fn schemas_have_the_bytes_that_arrow_reads() {
        let metadata = [
            ("sparkles.table", "nodes".to_string()),
            ("sparkles.commit", "7".to_string()),
        ];
        let nodes = [column("index", Type::UInt32), column("node", Type::Utf8)];
        let message = schema_of(&nodes, &metadata);
        check(
            &message,
            384,
            concat!(
                "ffffffff78010000100000000c00180004000600080010000c0000000400010020000000",
                "0000000000000000000000000a001000040008000c000000000000001000000000000000",
                "080000009c000000020000001c00000060000000100014000400080009000c0000001000",
                "000000001400000010000000000200001c0000002400000005000000696e646578000000",
                "080009000400080008000000200000000000000000000000100014000400080009000c00",
                "000010001000000010000000000500001c0000001c000000040000006e6f646500000000",
                "0400040000000000080000000000000002000000140000004800000008000c0004000800",
                "000000000c00000008000000180000000e000000737061726b6c65732e7461626c650000",
                "050000006e6f64657300000008000c0004000800000000000c0000000800000018000000",
                "0f000000737061726b6c65732e636f6d6d6974000100000037",
            ),
        );
        let edges = [
            column("src", Type::UInt32),
            column("dst", Type::UInt32),
            column("weight", Type::Float32),
        ];
        check(
            &schema_of(&edges, &[]),
            320,
            concat!(
                "ffffffff38010000100000000c00180004000600080010000c0000000400010020000000",
                "0000000000000000000000000a001000040008000c000000000000001000000000000000",
                "08000000e8000000030000001c00000060000000a4000000100014000400080009000c00",
                "000010001000000010000000000200001c00000024000000030000007372630008000900",
                "04000800000000000c000000200000000000000000000000100014000400080009000c00",
                "000010001000000010000000000200001c00000024000000030000006473740008000900",
                "04000800000000000c000000200000000000000000000000100014000400080009000c00",
                "000010001000000010000000000300001c00000020000000060000007765696768740000",
                "06000600040000000800000001",
            ),
        );
    }

    #[test]
    fn a_batch_header_has_the_bytes_that_arrow_reads() {
        let columns: [&[usize]; 2] = [&[12], &[16, 31]];
        let mut header = Vec::new();
        let size = batch(&mut header, 3, &columns).unwrap();
        assert_eq!(size, header.len() + 3 * 64);
        assert_eq!(batch_bytes(&columns).unwrap(), BATCH_HEADER_BYTES + 3 * 64);
        check(
            &header,
            256,
            concat!(
                "fffffffff8000000100000000c00180004000600080010000c0000000400030020000000",
                "00000000c0000000000000000a0018000800100014000000000000001000000000000000",
                "03000000000000000c000000300000000000000002000000030000000000000000000000",
                "000000000300000000000000000000000000000000000000050000000000000000000000",
                "000000000000000000000000000000000c00000000000000400000000000000000000000",
                "000000004000000000000000100000000000000080000000000000001f",
            ),
        );
    }

    #[test]
    fn a_body_past_the_format_is_refused() {
        let bodies: [&[&[usize]]; 3] = [
            &[&[usize::MAX]],
            &[&[usize::MAX / 2], &[usize::MAX / 2]],
            &[&[i64::MAX as usize]],
        ];
        for columns in bodies {
            assert!(batch_bytes(columns).is_err());
            let mut out = Vec::new();
            assert!(batch(&mut out, 1, columns).is_err());
            assert!(out.is_empty());
        }
    }

    #[test]
    fn metadata_past_a_signed_size_is_refused() {
        let most = i32::MAX as usize;
        let fixed = schema_bytes(3, [0]).unwrap();
        assert_eq!(schema_bytes(3, [most - fixed]).unwrap(), most);
        assert!(schema_bytes(3, [most - fixed + 1]).is_err());
        // the sum of the entries counts, and it may not wrap
        assert!(schema_bytes(3, [most / 2, most / 2]).is_err());
        assert!(schema_bytes(3, [usize::MAX, 1]).is_err());
        assert!(schema_bytes(usize::MAX, []).is_err());
    }

    #[test]
    fn the_widest_batch_header_stays_within_its_bound() {
        let mut out = Vec::new();
        batch(&mut out, 1, &[&[4, 4], &[4, 4], &[4, 4]]).unwrap();
        assert!(out.len() <= BATCH_HEADER_BYTES);
    }
}
