//! Sorted runs of permutation keys on disk, their k-way merge, and the sort within the
//! runs of a first column that turns one sorted permutation into another.
//!
//! A run starts with a versioned magic and an exact little-endian u64 row count.
//! It holds blocks of up to [`RUN_BLOCK`] keys. A block starts with its
//! row count and the byte length of each column (five little-endian `u32`), followed by
//! the four columns. A column holds the differences of its values as zig-zag varints,
//! like a permutation block, compressed with the loader's codec (see [`codec`]) after the
//! length of the varints as a little-endian `u32`. Sorted keys compress to about a
//! quarter of their 32 bytes.

use super::codec;
use crate::error::{Budget, BudgetKind, Error, Result};
use crate::index::{Key, decode_varints_strided, encode_deltas};
use parking_lot::{Condvar, Mutex, MutexGuard};
use rayon::prelude::*;
use std::fs::File;
use std::io::{BufRead, BufReader, BufWriter, Read, Seek, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread::Scope;
use tempfile::TempPath;

/// Keys per block of a run file.
pub(super) const RUN_BLOCK: usize = 32 * 1024;
/// The most runs of a merge that each get a reader thread. A wider merge decodes them in
/// the merging thread. A reader holds a codec context and up to four decoded blocks of
/// 1 MiB, so the readers of one merge stay near 32 MiB.
pub(super) const MAX_READERS: usize = 8;
/// Decoded blocks a reader thread keeps ahead of the merge.
const READ_AHEAD: usize = 2;
/// Bytes of a block header: rows and four column lengths.
const HEADER: usize = 20;

const MAGIC: &[u8; 8] = b"SPKRUN\0\x01";
const PREAMBLE: u64 = 16;
const UNFINISHED: u64 = u64::MAX;

fn charged_size(current: u64, bytes: usize, budget: Option<(u64, u64)>) -> Result<u64> {
    let overflow = || Error::invalid("run byte count overflow");
    let next = current.checked_add(bytes as u64).ok_or_else(overflow)?;
    if let Some((base, limit)) = budget {
        let requested = base.checked_add(next).ok_or_else(overflow)?;
        if requested > limit {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::Spill,
                limit,
                requested,
            }));
        }
    }
    Ok(next)
}

fn start_run(
    w: &mut BufWriter<File>,
    rows: Option<usize>,
    budget: Option<(u64, u64)>,
) -> Result<u64> {
    let rows = match rows {
        None => UNFINISHED,
        Some(n) if n as u64 == UNFINISHED => return Err(Error::invalid("run row count overflow")),
        Some(n) => n as u64,
    };
    charged_size(0, PREAMBLE as usize, budget)?;
    w.write_all(MAGIC)?;
    w.write_all(&rows.to_le_bytes())?;
    Ok(PREAMBLE)
}

/// Write keys as a sorted run file, enforcing an optional `(already_used, limit)` spill
/// disk byte cap before writing each encoded block.
///
/// Uses a bounded `BufWriter` of `io_buf_bytes` (clamped to at least 4 KiB) and encodes
/// one block of at most `block_rows` (clamped to `1..=RUN_BLOCK`) keys at a time without
/// parallel block buffering so peak heap usage stays strictly within
/// `io_buf_bytes.max(4096) + encode_block_scratch_bytes(block_rows)`.
pub(super) fn write_run_bounded(
    path: &Path,
    keys: &[Key],
    io_buf_bytes: usize,
    block_rows: usize,
    disk_budget: Option<(u64, u64)>,
) -> Result<u64> {
    let mut w = BufWriter::with_capacity(io_buf_bytes.max(4096), File::create(path)?);
    let block_rows = block_rows.clamp(1, RUN_BLOCK);
    let mut n = start_run(&mut w, Some(keys.len()), disk_budget)?;
    if !keys.is_empty() {
        let mut codec = codec::BlockCodec::new()?;
        let mut raw = Vec::new();
        let mut cols: [Vec<u8>; 4] = Default::default();
        for chunk in keys.chunks(block_rows) {
            n = write_encoded_block(
                &mut w,
                chunk,
                n,
                disk_budget,
                &mut codec,
                &mut raw,
                &mut cols,
            )?;
        }
    }
    w.flush()?;
    Ok(n)
}

/// Write keys as a sorted run file. Returns its size.
///
/// Up to `group` blocks are encoded in parallel and held until they are written.
pub(super) fn write_run(path: &Path, keys: &[Key], group: usize) -> Result<u64> {
    write_blocks(path, keys.len(), group, &Default::default(), |r| {
        encode_block(&keys[r])
    })
}

/// Read the logical columns directly from packed sort rows, without
/// staging a full-width block of keys before delta encoding.
pub(super) fn write_packed<R: Sync>(
    path: &Path,
    rows: &[R],
    group: usize,
    column: impl Fn(&R, usize) -> u64 + Sync,
) -> Result<u64> {
    write_blocks(path, rows.len(), group, &Default::default(), |r| {
        encode_rows(&rows[r], &column)
    })
}

/// Write a run file of `len` keys whose blocks `fill` produces: it puts the keys of a
/// range of rows into the buffer it is given.
pub(super) fn write_run_from(
    path: &Path,
    len: usize,
    group: usize,
    disk: &super::ParseDisk,
    fill: impl Fn(Range<usize>, &mut Vec<Key>) + Sync,
) -> Result<u64> {
    try_write_run_from(path, len, group, disk, |r, keys| {
        fill(r, keys);
        Ok(())
    })
}

/// [`write_run_from`] with a `fill` that can fail, such as on an interrupt. The first
/// error ends the write and leaves an unusable file.
pub(super) fn try_write_run_from(
    path: &Path,
    len: usize,
    group: usize,
    disk: &super::ParseDisk,
    fill: impl Fn(Range<usize>, &mut Vec<Key>) -> Result<()> + Sync,
) -> Result<u64> {
    write_blocks(path, len, group, disk, |r| {
        let expected = r.len();
        let mut keys = Vec::with_capacity(expected);
        fill(r, &mut keys)?;
        if keys.len() != expected {
            return Err(Error::invalid("wrong number of rows in batch block"));
        }
        encode_block(&keys)
    })
}

/// Encode the blocks of `len` rows, `group` of them in parallel, and write them in order.
fn write_blocks(
    path: &Path,
    len: usize,
    group: usize,
    disk: &super::ParseDisk,
    encode: impl Fn(Range<usize>) -> Result<Vec<u8>> + Sync,
) -> Result<u64> {
    let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
    disk.admit(PREAMBLE)?;
    let mut n = start_run(&mut w, Some(len), None)?;
    let step = RUN_BLOCK.saturating_mul(group.max(1));
    for start in (0..len).step_by(step) {
        let end = start.saturating_add(step).min(len);
        let blocks: Vec<Vec<u8>> = (start..end)
            .step_by(RUN_BLOCK)
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|b| encode(b..b.saturating_add(RUN_BLOCK).min(end)))
            .collect::<Result<_>>()?;
        for b in blocks {
            let next = charged_size(n, b.len(), None)?;
            disk.admit(b.len() as u64)?;
            w.write_all(&b)?;
            n = next;
        }
    }
    w.flush()?;
    Ok(n)
}

/// Streams sorted keys into a run file one block (at most `block_rows <= RUN_BLOCK` keys)
/// at a time with strictly bounded memory, owning its scoped block encoder so codec
/// working sets are freed as soon as the writer is finished or dropped.
pub(super) struct RunWriter {
    w: BufWriter<File>,
    codec: codec::BlockCodec,
    block: Vec<Key>,
    block_rows: usize,
    raw: Vec<u8>,
    cols: [Vec<u8>; 4],
    bytes: u64,
    // None latches a failed push. A later finish must not patch the header.
    keys: Option<u64>,
    disk_budget: Option<(u64, u64)>,
}

impl RunWriter {
    pub(super) fn create(
        path: &Path,
        io_buf_bytes: usize,
        block_rows: usize,
        disk_budget: Option<(u64, u64)>,
    ) -> Result<Self> {
        Self::from_file(File::create(path)?, io_buf_bytes, block_rows, disk_budget)
    }

    fn from_file(
        file: File,
        io_buf_bytes: usize,
        block_rows: usize,
        disk_budget: Option<(u64, u64)>,
    ) -> Result<Self> {
        let mut w = BufWriter::with_capacity(io_buf_bytes.max(4096), file);
        // Until finish patches the count, even a block-aligned partial file is invalid.
        let bytes = start_run(&mut w, None, disk_budget)?;
        Ok(Self {
            w,
            codec: codec::BlockCodec::new()?,
            block: Vec::new(),
            block_rows: block_rows.clamp(1, RUN_BLOCK),
            raw: Vec::new(),
            cols: Default::default(),
            bytes,
            keys: Some(0),
            disk_budget,
        })
    }

    #[inline]
    pub(super) fn push(&mut self, key: Key) -> Result<()> {
        if self.block.len() == self.block.capacity() && self.block.capacity() < self.block_rows {
            let min_cap = 1024usize.min(self.block_rows);
            let next = self
                .block
                .capacity()
                .saturating_mul(2)
                .clamp(min_cap, self.block_rows);
            self.block.reserve_exact(next - self.block.len());
        }
        let next = self
            .keys
            .take()
            .ok_or_else(|| Error::invalid("failed run writer"))?
            .checked_add(1)
            .filter(|&n| n != UNFINISHED)
            .ok_or_else(|| Error::invalid("run row count overflow"))?;
        self.block.push(key);
        if self.block.len() >= self.block_rows {
            self.flush_block()?;
        }
        self.keys = Some(next);
        Ok(())
    }

    fn flush_block(&mut self) -> Result<()> {
        if self.block.is_empty() {
            return Ok(());
        }
        self.bytes = write_encoded_block(
            &mut self.w,
            &self.block,
            self.bytes,
            self.disk_budget,
            &mut self.codec,
            &mut self.raw,
            &mut self.cols,
        )?;
        self.block.clear();
        Ok(())
    }

    /// Flush any trailing keys and return `(bytes_written, keys_written)`.
    pub(super) fn finish(mut self) -> Result<(u64, u64)> {
        let keys = self
            .keys
            .ok_or_else(|| Error::invalid("failed run writer"))?;
        self.flush_block()?;
        self.w.flush()?;
        let file = self.w.get_mut();
        file.seek(std::io::SeekFrom::Start(MAGIC.len() as u64))?;
        file.write_all(&keys.to_le_bytes())?;
        Ok((self.bytes, keys))
    }
}

/// Encode `rows` into reusable `cols` buffers and write the header and columns directly
/// to `w` after checking `disk_budget`, avoiding an extra assembled `Vec<u8>` copy.
fn write_encoded_block(
    w: &mut BufWriter<File>,
    rows: &[Key],
    already_written: u64,
    disk_budget: Option<(u64, u64)>,
    codec: &mut codec::BlockCodec,
    raw: &mut Vec<u8>,
    cols: &mut [Vec<u8>; 4],
) -> Result<u64> {
    let head = encode_columns(rows, raw, cols, |k, c| k[c], |bytes| codec.compress(bytes))?;
    let block_bytes = HEADER + cols.iter().map(Vec::len).sum::<usize>();
    let next = charged_size(already_written, block_bytes, disk_budget)?;
    w.write_all(&head)?;
    for col in cols.iter() {
        w.write_all(col)?;
    }
    Ok(next)
}

/// Worst-case heap scratch bytes held simultaneously while encoding one run block of up to
/// `block_rows` keys via [`write_encoded_block`], including the active codec encoder's
/// internal working set (e.g. LZ4's 16 KiB hash search table or zstd's encoder context).
pub(super) fn encode_block_scratch_bytes(block_rows: usize) -> usize {
    let r = block_rows.clamp(1, RUN_BLOCK);
    let max_raw = r.saturating_mul(10);
    // `encode_deltas` pushes varint bytes sequentially, so `raw`'s Vec capacity can double
    // up to the next power of two above `max_raw`.
    let max_raw_cap = max_raw.checked_next_power_of_two().unwrap_or(max_raw);
    let max_comp = codec::max_compressed_size(max_raw);
    let max_col = 4usize.saturating_add(max_comp);
    // Simultaneously live during column 3: `raw`, all four `cols` (allocated with
    // `reserve_exact`), the `comp` Vec returned by `codec::compress`, and the encoder's
    // internal working set (hash table or compression context).
    max_raw_cap
        .saturating_add(max_col.saturating_mul(4))
        .saturating_add(max_comp)
        .saturating_add(codec::encoder_working_set_bytes())
}

/// Worst-case heap bytes held by one inline [`Cursor`] reading blocks of up to
/// `block_rows` keys with `io_buf_bytes` buffered I/O (excluding the shared per-thread
/// codec decoder context, which is accounted for once per merge or replay).
pub(super) fn cursor_working_set_bytes(block_rows: usize, io_buf_bytes: usize) -> usize {
    let r = block_rows.clamp(1, RUN_BLOCK);
    let io = io_buf_bytes.max(4096);
    let decoded_keys = r.saturating_mul(size_of::<Key>());
    let max_raw = r.saturating_mul(10);
    let max_col = 4usize.saturating_add(codec::max_compressed_size(max_raw));
    io.saturating_add(decoded_keys)
        .saturating_add(max_col)
        .saturating_add(max_raw)
}

/// Worst-case heap bytes held by one [`RunWriter`] buffering and encoding blocks of up to
/// `block_rows` keys with `io_buf_bytes` buffered I/O (including the codec encoder's
/// internal working set).
pub(super) fn run_writer_working_set_bytes(block_rows: usize, io_buf_bytes: usize) -> usize {
    let r = block_rows.clamp(1, RUN_BLOCK);
    let io = io_buf_bytes.max(4096);
    let block_keys = r.saturating_mul(size_of::<Key>());
    io.saturating_add(block_keys)
        .saturating_add(encode_block_scratch_bytes(r))
}

/// One block of a run file. Its buffer is allocated at its final size, because a group of
/// encoded blocks waits in memory until it is written.
fn encode_block(rows: &[Key]) -> Result<Vec<u8>> {
    encode_rows(rows, |k, c| k[c])
}

fn encode_rows<R>(rows: &[R], column: impl Fn(&R, usize) -> u64) -> Result<Vec<u8>> {
    let mut raw = Vec::new();
    let mut cols: [Vec<u8>; 4] = Default::default();
    let head = encode_columns(rows, &mut raw, &mut cols, column, codec::compress)?;
    let mut out = Vec::with_capacity(HEADER + cols.iter().map(Vec::len).sum::<usize>());
    out.extend_from_slice(&head);
    for c in &cols {
        out.extend_from_slice(c);
    }
    Ok(out)
}

/// Both the parallel and bounded writers use the same block representation.
fn encode_columns<R>(
    rows: &[R],
    raw: &mut Vec<u8>,
    cols: &mut [Vec<u8>; 4],
    column: impl Fn(&R, usize) -> u64,
    mut compress: impl FnMut(&[u8]) -> Result<Vec<u8>>,
) -> Result<[u8; HEADER]> {
    if !(1..=RUN_BLOCK).contains(&rows.len()) {
        return Err(Error::invalid("invalid run block row count"));
    }
    let mut head = [0; HEADER];
    head[..4].copy_from_slice(&(rows.len() as u32).to_le_bytes());
    for (c, out) in cols.iter_mut().enumerate() {
        raw.clear();
        encode_deltas(rows.iter().map(|k| column(k, c)), raw);
        let comp = compress(raw)?;
        // At most RUN_BLOCK ten-byte varints, compressed by the selected backend.
        out.clear();
        out.reserve_exact(4 + comp.len());
        out.extend_from_slice(&(raw.len() as u32).to_le_bytes());
        out.extend_from_slice(&comp);
        let len = u32::try_from(out.len()).map_err(|_| Error::invalid("run column too long"))?;
        head[4 + 4 * c..8 + 4 * c].copy_from_slice(&len.to_le_bytes());
    }
    Ok(head)
}

/// Decode one column of `rows` values from `bytes` into the column `c` of `keys`, with
/// `raw` as a buffer. The index's decoder writes the values into the keys in place.
fn decode_column_with(
    bytes: &[u8],
    c: usize,
    keys: &mut [Key],
    raw: &mut Vec<u8>,
    decompress: impl FnOnce(&[u8], usize, &mut Vec<u8>, &str) -> Result<()>,
) -> Result<()> {
    let bad = || Error::Corrupt("run block column".into());
    let (len, comp) = bytes.split_first_chunk::<4>().ok_or_else(bad)?;
    let len = u32::from_le_bytes(*len) as usize;
    // a varint takes at most 10 bytes: a larger size is damage
    if len > keys.len().saturating_mul(10) {
        return Err(bad());
    }
    raw.clear();
    if raw.capacity() < len {
        raw.reserve_exact(len);
    }
    decompress(comp, len, raw, "run")?;
    let rows = keys.len();
    // the column's values sit 4 apart in the flattened keys, from position c
    let out = keys.as_flattened_mut().get_mut(c..).ok_or_else(bad)?;
    decode_varints_strided::<4>(raw, out, rows).map_err(|_| bad())
}

#[cfg(test)]
fn decode_column(bytes: &[u8], c: usize, keys: &mut [Key], raw: &mut Vec<u8>) -> Result<()> {
    decode_column_with(bytes, c, keys, raw, codec::decompress)
}

/// Reads a run file block by block.
pub(super) struct RunReader {
    r: BufReader<File>,
    buf: Vec<u8>,
    /// a decompressed column
    raw: Vec<u8>,
    /// maximum allowed rows per block (bounded to `1..=RUN_BLOCK`)
    max_block_rows: usize,
    declared: u64,
    /// optional exact total row count expected across the entire run file
    expected_len: Option<u64>,
    /// total rows decoded so far
    decoded: u64,
}

impl RunReader {
    pub(super) fn open(path: &Path) -> Result<RunReader> {
        Self::open_with_bounds(path, 1 << 20, RUN_BLOCK, None)
    }

    pub(super) fn open_with_bounds(
        path: &Path,
        io_buf_bytes: usize,
        max_block_rows: usize,
        expected_len: Option<u64>,
    ) -> Result<RunReader> {
        let mut r = BufReader::with_capacity(io_buf_bytes.max(4096), File::open(path)?);
        let mut word = [0; 8];
        r.read_exact(&mut word)?;
        if &word != MAGIC {
            return Err(Error::Corrupt("unknown run file version".into()));
        }
        r.read_exact(&mut word)?;
        let declared = u64::from_le_bytes(word);
        if declared == UNFINISHED {
            return Err(Error::Corrupt("unfinished run file".into()));
        }
        Ok(RunReader {
            r,
            declared,
            buf: Vec::new(),
            raw: Vec::new(),
            max_block_rows: max_block_rows.clamp(1, RUN_BLOCK),
            expected_len,
            decoded: 0,
        })
    }

    /// Decode the next block's keys into `keys`, reusing its allocation, with `decompress`
    /// handling block decompression. Returns `false` at the end of the file.
    fn next_block_into_with(
        &mut self,
        keys: &mut Vec<Key>,
        mut decompress: impl FnMut(&[u8], usize, &mut Vec<u8>, &str) -> Result<()>,
    ) -> Result<bool> {
        if self.r.fill_buf()?.is_empty() {
            keys.clear();
            let expected = self
                .expected_len
                .unwrap_or(self.declared)
                .max(self.declared);
            if self.decoded != expected {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    format!(
                        "truncated run file: decoded {} of {expected} rows",
                        self.decoded
                    ),
                )
                .into());
            }
            return Ok(false);
        }
        let mut head = [0u8; HEADER];
        self.r.read_exact(&mut head)?;
        let u32_at = |i: usize| u32::from_le_bytes(head[i..i + 4].try_into().unwrap()) as usize;
        let rows = u32_at(0);
        if rows == 0 || rows > self.max_block_rows {
            return Err(Error::Corrupt(format!("run block of {rows} rows")));
        }
        let next_decoded = self
            .decoded
            .checked_add(rows as u64)
            .ok_or_else(|| Error::Corrupt("run row count overflow".into()))?;
        let expected = self
            .expected_len
            .unwrap_or(self.declared)
            .min(self.declared);
        if next_decoded > expected {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("corrupt run file: decoded {next_decoded} rows, expected {expected}"),
            )
            .into());
        }
        let max_col_bytes =
            4usize.saturating_add(codec::max_compressed_size(rows.saturating_mul(10)));
        keys.clear();
        if keys.capacity() < rows {
            keys.reserve_exact(rows);
        }
        keys.resize(rows, [0u64; 4]);
        for c in 0..4 {
            let col_len = u32_at(4 + 4 * c);
            if col_len < 4 || col_len > max_col_bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!("corrupt run block column {c} length {col_len} (max {max_col_bytes})"),
                )
                .into());
            }
            self.buf.clear();
            if self.buf.capacity() < col_len {
                self.buf.reserve_exact(col_len);
            }
            self.buf.resize(col_len, 0);
            self.r.read_exact(&mut self.buf)?;
            decode_column_with(&self.buf, c, keys, &mut self.raw, &mut decompress)?;
        }
        self.decoded = next_decoded;
        Ok(true)
    }

    /// Decode the next block's keys into `keys`, reusing its allocation. Returns `false`
    /// at the end of the file.
    pub(super) fn next_block_into(&mut self, keys: &mut Vec<Key>) -> Result<bool> {
        self.next_block_into_with(keys, codec::decompress)
    }

    /// Decode the next block's keys into `keys` using the caller-owned `decoder`, avoiding
    /// thread-local codec retention. Returns `false` at the end of the file.
    pub(super) fn next_block_into_with_decoder(
        &mut self,
        keys: &mut Vec<Key>,
        decoder: &mut codec::BlockDecoder,
    ) -> Result<bool> {
        self.next_block_into_with(keys, |comp, len, raw, what| {
            decoder.decompress(comp, len, raw, what)
        })
    }

    /// The next block's keys, `None` at the end of the file.
    #[cfg(test)]
    pub(super) fn next_block(&mut self) -> Result<Option<Vec<Key>>> {
        let mut keys = Vec::new();
        if self.next_block_into(&mut keys)? {
            Ok(Some(keys))
        } else {
            Ok(None)
        }
    }

    /// The next block's keys decoded via `decoder`, `None` at the end of the file.
    pub(super) fn next_block_with_decoder(
        &mut self,
        decoder: &mut codec::BlockDecoder,
    ) -> Result<Option<Vec<Key>>> {
        let mut keys = Vec::new();
        if self.next_block_into_with_decoder(&mut keys, decoder)? {
            Ok(Some(keys))
        } else {
            Ok(None)
        }
    }
}

enum Source {
    /// decoded in the merging thread
    Inline(RunReader),
    /// decoded ahead by a thread of its own
    Thread(Receiver<Result<Vec<Key>>>),
}

/// The read position in one sorted run.
pub(super) struct Cursor {
    src: Source,
    block: Vec<Key>,
    pos: usize,
}

impl Cursor {
    /// A run decoded in the thread that reads it.
    pub(super) fn inline(path: &Path) -> Result<Cursor> {
        Self::inline_with_bounds(path, 64 << 10, RUN_BLOCK, None)
    }

    /// A run decoded in the thread that reads it, using a bounded I/O read buffer, a
    /// maximum block row bound, and exact decoded row count verification when
    /// `expected_len` is provided.
    pub(super) fn inline_with_bounds(
        path: &Path,
        io_buf_bytes: usize,
        max_block_rows: usize,
        expected_len: Option<u64>,
    ) -> Result<Cursor> {
        Ok(Cursor {
            src: Source::Inline(RunReader::open_with_bounds(
                path,
                io_buf_bytes,
                max_block_rows,
                expected_len,
            )?),
            block: Vec::new(),
            pos: 0,
        })
    }

    /// A run decoded ahead by a thread of `scope`.
    pub(super) fn threaded<'s>(scope: &'s Scope<'s, '_>, path: PathBuf) -> Cursor {
        let (tx, rx) = sync_channel(READ_AHEAD);
        scope.spawn(move || {
            let mut r = match RunReader::open(&path) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let mut decoder = match codec::BlockDecoder::new() {
                Ok(d) => d,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            loop {
                match r.next_block_with_decoder(&mut decoder) {
                    Ok(Some(b)) => {
                        // the merge stopped early (an error elsewhere)
                        if tx.send(Ok(b)).is_err() {
                            return;
                        }
                    }
                    Ok(None) => return,
                    Err(e) => {
                        let _ = tx.send(Err(e));
                        return;
                    }
                }
            }
        });
        Cursor {
            src: Source::Thread(rx),
            block: Vec::new(),
            pos: 0,
        }
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn next(&mut self) -> Result<Option<Key>> {
        self.next_inner(None)
    }

    #[inline]
    pub(super) fn next_with_decoder(
        &mut self,
        decoder: &mut codec::BlockDecoder,
    ) -> Result<Option<Key>> {
        self.next_inner(Some(decoder))
    }

    #[inline]
    fn next_inner(&mut self, mut decoder: Option<&mut codec::BlockDecoder>) -> Result<Option<Key>> {
        while self.pos == self.block.len() {
            let has_block = match &mut self.src {
                Source::Inline(r) => match decoder.as_deref_mut() {
                    Some(dec) => r.next_block_into_with_decoder(&mut self.block, dec)?,
                    None => r.next_block_into(&mut self.block)?,
                },
                Source::Thread(rx) => match rx.recv() {
                    Ok(b) => {
                        self.block = b?;
                        true
                    }
                    Err(_) => false,
                },
            };
            if has_block {
                self.pos = 0;
            } else {
                self.block = Vec::new();
                self.pos = 0;
                return Ok(None);
            }
        }
        let k = self.block[self.pos];
        self.pos += 1;
        Ok(Some(k))
    }
}

/// Merge sorted runs, calling `out` for every key in order (repeats included).
/// Uses a fast 2-way merge for 2 runs and a loser tournament tree for >= 3 runs
/// (one comparison per level instead of two, and no key copies during sift).
pub(super) fn merge(cursors: &mut [Cursor], mut out: impl FnMut(Key) -> Result<()>) -> Result<()> {
    let mut decoder = cursors
        .iter()
        .any(|c| matches!(&c.src, Source::Inline(_)))
        .then(codec::BlockDecoder::new)
        .transpose()?;
    if let [c] = cursors {
        while let Some(k) = c.next_inner(decoder.as_mut())? {
            out(k)?;
        }
        return Ok(());
    }
    if let [a, b] = cursors {
        let mut ka = a.next_inner(decoder.as_mut())?;
        let mut kb = b.next_inner(decoder.as_mut())?;
        while let (Some(va), Some(vb)) = (ka, kb) {
            if va <= vb {
                out(va)?;
                ka = a.next_inner(decoder.as_mut())?;
            } else {
                out(vb)?;
                kb = b.next_inner(decoder.as_mut())?;
            }
        }
        while let Some(va) = ka {
            out(va)?;
            ka = a.next_inner(decoder.as_mut())?;
        }
        while let Some(vb) = kb {
            out(vb)?;
            kb = b.next_inner(decoder.as_mut())?;
        }
        return Ok(());
    }
    let k = cursors.len();
    let leaves = k.next_power_of_two();
    let empty = k;
    let mut heads: Vec<Option<Key>> = Vec::with_capacity(k);
    for c in cursors.iter_mut() {
        heads.push(c.next_inner(decoder.as_mut())?);
    }
    let mut losers = vec![empty; leaves];
    let play = |a: usize, b: usize, heads: &[Option<Key>]| {
        if b == empty {
            (a, b)
        } else if a == empty {
            (b, a)
        } else if (heads[a].unwrap(), a) <= (heads[b].unwrap(), b) {
            (a, b)
        } else {
            (b, a)
        }
    };
    let mut winner = empty;
    for i in 0..leaves {
        winner = if i < k && heads[i].is_some() {
            i
        } else {
            empty
        };
        let mut node = leaves + i;
        while node > 1 {
            let parent = node / 2;
            if node.is_multiple_of(2) {
                losers[parent] = winner;
                break;
            }
            (winner, losers[parent]) = play(winner, losers[parent], &heads);
            node = parent;
        }
    }
    while winner != empty {
        let i = winner;
        out(heads[i].unwrap())?;
        heads[i] = cursors[i].next_inner(decoder.as_mut())?;
        if heads[i].is_none() {
            winner = empty;
        }
        let mut parent = (leaves + i) / 2;
        while parent != 0 {
            (winner, losers[parent]) = play(winner, losers[parent], &heads);
            parent /= 2;
        }
    }
    Ok(())
}

/// Groups of at least this many keys are sorted in parallel.
pub(super) const PAR_SORT_MIN: usize = 1 << 16;

/// Reduce a large merge in levels. These files are already in the
/// permutation's physical key order. Preserve duplicates for the final
/// consumer and remove inputs only after the replacement has flushed.
pub(super) fn compact(
    files: &mut Vec<TempPath>,
    fan_in: usize,
    interrupt: Option<&super::InterruptFn>,
) -> Result<u64> {
    let mut bytes = 0u64;
    while files.len() > fan_in {
        // All paths are owned, including completed groups in this level.
        // Any early return drops both levels and the unfinished output.
        let mut next = Vec::new();
        let mut inputs = std::mem::take(files).into_iter();
        while !inputs.as_slice().is_empty() {
            let mut group: Vec<_> = inputs.by_ref().take(fan_in).collect();
            if group.len() == 1 {
                next.append(&mut group);
                break;
            }
            let (file, path) =
                tempfile::NamedTempFile::new_in(group[0].parent().unwrap())?.into_parts();
            let mut writer = RunWriter::from_file(file, 64 << 10, RUN_BLOCK, None)?;
            let mut cursors = group
                .iter()
                .map(|p| Cursor::inline(p))
                .collect::<Result<Vec<_>>>()?;
            let mut n = 0u64;
            merge(&mut cursors, |k| {
                if n.is_multiple_of(super::INTERRUPT_EVERY)
                    && let Some(f) = interrupt
                {
                    f()?;
                }
                n += 1;
                writer.push(k)
            })?;
            drop(cursors);
            bytes = bytes
                .checked_add(writer.finish()?.0)
                .ok_or_else(|| Error::invalid("merged run byte count overflow"))?;
            for p in group {
                p.close()?;
            }
            next.push(path);
        }
        *files = next;
    }
    Ok(bytes)
}

/// Sorts the keys of each run of equal first columns, which arrive in first-column order:
/// a permutation sorted on the same first column as the input, by the other columns.
/// A run larger than the memory budget is sorted in parts spilled to disk and merged.
pub(super) struct Regroup<'a, const N: usize> {
    pool: &'a rayon::ThreadPool,
    // The leader is shared. Default-only builds also omit the graph.
    buf: Vec<[u64; N]>,
    cur: Option<u64>,
    budget: usize,
    fan_in: usize,
    interrupt: Option<super::InterruptFn>,
    spills: Vec<TempPath>,
    tmp: PathBuf,
    name: String,
    spilled: usize,
    /// bytes of the spill files written so far
    pub(super) spilled_bytes: u64,
}

impl<'a, const N: usize> Regroup<'a, N> {
    pub(super) fn new(
        pool: &'a rayon::ThreadPool,
        tmp: &Path,
        name: &str,
        budget: usize,
        fan_in: usize,
        interrupt: Option<super::InterruptFn>,
    ) -> Self {
        Regroup {
            pool,
            buf: Vec::new(),
            cur: None,
            budget: budget.max(1),
            fan_in,
            interrupt,
            spills: Vec::new(),
            tmp: tmp.to_path_buf(),
            name: name.to_string(),
            spilled: 0,
            spilled_bytes: 0,
        }
    }

    /// Whether `k` belongs to another group than the last key.
    #[inline]
    fn starts_group(&self, k: &Key) -> bool {
        self.cur != Some(k[0])
    }

    /// Add a key of the current group. `room` is called with the rows that the buffer is
    /// about to hold before it grows.
    #[inline]
    fn add(&mut self, k: Key, room: &mut impl FnMut(usize) -> Result<()>) -> Result<()> {
        self.cur = Some(k[0]);
        if self.buf.len() == self.buf.capacity() {
            let cap = self.buf.len().saturating_mul(2).max(4).min(self.budget);
            room(cap)?;
            self.buf.reserve_exact(cap - self.buf.len());
        }
        debug_assert!(N == 3 || (N == 2 && k[3] == crate::id::Id::DEFAULT_GRAPH.0));
        self.buf.push(std::array::from_fn(|i| k[i + 1]));
        if self.buf.len() >= self.budget {
            self.spill()?;
        }
        Ok(())
    }

    #[inline]
    pub(super) fn push(&mut self, k: Key, out: &mut impl FnMut(Key) -> Result<()>) -> Result<()> {
        if self.starts_group(&k) {
            self.finish(out)?;
        }
        self.add(k, &mut |_| Ok(()))
    }

    fn spill(&mut self) -> Result<()> {
        let p = self
            .tmp
            .join(format!("{}-spill-{}", self.name, self.spilled));
        self.spilled = self
            .spilled
            .checked_add(1)
            .ok_or_else(|| Error::invalid("spill count overflow"))?;
        let p = TempPath::try_from_path(p)?;
        let bytes = self.pool.install(|| {
            self.buf.par_sort_unstable();
            write_run_from(
                &p,
                self.buf.len(),
                self.fan_in.min(4),
                &Default::default(),
                |range, block| {
                    let leader = self.cur.unwrap();
                    block.extend(self.buf[range].iter().map(|row| key(leader, row)));
                },
            )
        })?;
        self.spilled_bytes = self
            .spilled_bytes
            .checked_add(bytes)
            .ok_or_else(|| Error::invalid("spill byte count overflow"))?;
        self.spills.push(p);
        self.buf.clear();
        Ok(())
    }

    /// The current group, sorted. The next key starts another one.
    fn take(&mut self) -> Result<Option<Group<N>>> {
        let Some(leader) = self.cur.take() else {
            return Ok(None);
        };
        if self.spills.is_empty() {
            if self.buf.len() >= PAR_SORT_MIN {
                self.pool.install(|| self.buf.par_sort_unstable());
            } else {
                self.buf.sort_unstable();
            }
        } else {
            if !self.buf.is_empty() {
                self.cur = Some(leader);
                self.spill()?;
                self.cur = None;
            }
            self.buf = Vec::new();
            let bytes = compact(&mut self.spills, self.fan_in, self.interrupt.as_ref())?;
            self.spilled_bytes = self
                .spilled_bytes
                .checked_add(bytes)
                .ok_or_else(|| Error::invalid("spill byte count overflow"))?;
        }
        Ok(Some(Group {
            leader,
            rows: std::mem::take(&mut self.buf),
            spills: std::mem::take(&mut self.spills),
        }))
    }

    /// Emit the current group.
    pub(super) fn finish(&mut self, out: &mut impl FnMut(Key) -> Result<()>) -> Result<()> {
        if let Some(group) = self.take()? {
            let mut rows = group.emit(false, out)?;
            // a large group's buffer is not kept for the many small ones after it
            if rows.capacity() <= PAR_SORT_MIN * 16 {
                rows.clear();
                self.buf = rows;
            }
        }
        Ok(())
    }

    /// Regroup the batches that `feed` passes on while a thread of its own emits the
    /// groups before the current one to `out`, so that `feed` does not wait for them.
    /// The groups in memory, with their places in the queue, hold at most the bytes of one
    /// budget together. At most [`Waiting::SPILLED`] groups before the current one are on
    /// disk, besides the runs of the current one.
    pub(super) fn overlapped(
        &mut self,
        feed: impl FnOnce(&mut dyn FnMut(Key) -> Result<()>) -> Result<()>,
        mut out: impl FnMut(Key) -> Result<()> + Send,
    ) -> Result<()> {
        let waiting = Waiting::default();
        let budget = self.budget;
        std::thread::scope(|s| {
            let (tx, rx) = std::sync::mpsc::channel::<Group<N>>();
            let waiting = &waiting;
            let emitter = s.spawn(move || {
                // Also wakes the feeding thread when `out` fails or panics.
                let _closed = CloseOnDrop(waiting);
                for group in rx {
                    let (rows, spilled) = group.size();
                    drop(group.emit(true, &mut out)?);
                    waiting.remove(rows, spilled);
                }
                Ok(())
            });
            let send = |group: Option<Group<N>>| {
                let Some(group) = group else { return Ok(()) };
                let (rows, spilled) = group.size();
                waiting.add(rows, spilled, budget)?;
                tx.send(group).map_err(|_| Error::Cancelled)
            };
            let fed = feed(&mut |k| {
                if self.starts_group(&k) {
                    send(self.take()?)?;
                }
                self.add(k, &mut |rows| waiting.room(budget - rows))
            })
            .and_then(|()| send(self.take()?));
            drop(tx);
            // The feeding side sees only that the emitter stopped, not why.
            match emitter.join() {
                Ok(Err(e)) if matches!(fed, Ok(()) | Err(Error::Cancelled)) => Err(e),
                Ok(_) => fed,
                Err(panic) => std::panic::resume_unwind(panic),
            }
        })
    }
}

/// The keys of one first column, sorted in memory or in spilled runs.
struct Group<const N: usize> {
    leader: u64,
    rows: Vec<[u64; N]>,
    spills: Vec<TempPath>,
}

#[inline]
fn key<const N: usize>(leader: u64, row: &[u64; N]) -> Key {
    [
        leader,
        row[0],
        row[1],
        row.get(2)
            .copied()
            .unwrap_or(crate::id::Id::DEFAULT_GRAPH.0),
    ]
}

impl<const N: usize> Group<N> {
    /// The memory of a waiting group besides its rows, in rows: its place in the queue, with
    /// the queue's links and the allocator's header of the row buffer.
    const QUEUED: usize =
        (size_of::<Self>() + 4 * size_of::<usize>()).div_ceil(size_of::<[u64; N]>());

    /// The rows it holds memory for while it waits, and whether it is on disk.
    fn size(&self) -> (usize, bool) {
        (self.rows.capacity() + Self::QUEUED, !self.spills.is_empty())
    }

    /// Pass the keys to `out` in order and return the row buffer. With `threads`, spilled
    /// runs are decoded ahead by threads of their own.
    fn emit(self, threads: bool, out: &mut impl FnMut(Key) -> Result<()>) -> Result<Vec<[u64; N]>> {
        if self.spills.is_empty() {
            for row in &self.rows {
                out(key(self.leader, row))?;
            }
        } else {
            std::thread::scope(|s| {
                let mut cursors = cursors(s, &self.spills, threads)?;
                merge(&mut cursors, out)
            })?;
            for p in self.spills {
                p.close()?;
            }
        }
        Ok(self.rows)
    }
}

/// Open `files` for a merge, each decoded ahead by a thread of `scope` when `threads` is
/// set and there are at most [`MAX_READERS`].
pub(super) fn cursors<'s>(
    scope: &'s Scope<'s, '_>,
    files: &[TempPath],
    threads: bool,
) -> Result<Vec<Cursor>> {
    files
        .iter()
        .map(|p| {
            if threads && files.len() <= MAX_READERS {
                Ok(Cursor::threaded(scope, p.to_path_buf()))
            } else {
                Cursor::inline(p)
            }
        })
        .collect()
}

/// The groups that [`Regroup::overlapped`] has yet to emit.
#[derive(Default)]
struct Waiting {
    state: Mutex<WaitingState>,
    changed: Condvar,
}

#[derive(Default)]
struct WaitingState {
    rows: usize,
    spilled: usize,
    closed: bool,
}

impl Waiting {
    /// Groups on disk that wait to be emitted or are being emitted.
    const SPILLED: usize = 2;

    fn wait(&self, ready: impl Fn(&WaitingState) -> bool) -> Result<MutexGuard<'_, WaitingState>> {
        let mut state = self.state.lock();
        while !state.closed && !ready(&state) {
            self.changed.wait(&mut state);
        }
        if state.closed {
            return Err(Error::Cancelled);
        }
        Ok(state)
    }

    /// Wait until the waiting groups hold at most `rows` rows.
    fn room(&self, rows: usize) -> Result<()> {
        self.wait(|s| s.rows <= rows).map(drop)
    }

    /// Add a group of `rows` rows once it fits in `budget` with the others. A group that
    /// does not fit by itself waits alone.
    fn add(&self, rows: usize, spilled: bool, budget: usize) -> Result<()> {
        let mut state = self.wait(|s| {
            (s.rows == 0 || s.rows.saturating_add(rows) <= budget)
                && (!spilled || s.spilled < Self::SPILLED)
        })?;
        state.rows += rows;
        state.spilled += usize::from(spilled);
        Ok(())
    }

    fn remove(&self, rows: usize, spilled: bool) {
        let mut state = self.state.lock();
        state.rows -= rows;
        state.spilled -= usize::from(spilled);
        self.changed.notify_all();
    }
}

struct CloseOnDrop<'a>(&'a Waiting);

impl Drop for CloseOnDrop<'_> {
    fn drop(&mut self) {
        self.0.state.lock().closed = true;
        self.0.changed.notify_all();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bulk_limits_compaction_polls_inside_a_merge_group() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let dir = tempfile::tempdir().unwrap();
        let mut files = Vec::new();
        for i in 0..3 {
            let path = dir.path().join(format!("run-{i}"));
            let rows: Vec<Key> = (0..17).map(|j| [j * 3 + i; 4]).collect();
            write_run(&path, &rows, 1).unwrap();
            files.push(TempPath::try_from_path(path).unwrap());
        }
        let calls = AtomicUsize::new(0);
        let interrupt: super::super::InterruptFn = Arc::new(move || {
            if calls.fetch_add(1, Ordering::Relaxed) == 1 {
                return Err(Error::Cancelled);
            }
            Ok(())
        });
        assert!(matches!(
            compact(&mut files, 2, Some(&interrupt)),
            Err(Error::Cancelled)
        ));
        assert!(dir.path().read_dir().unwrap().next().is_none());
    }

    #[test]
    fn compact_removes_replacements_on_cancellation_error_and_unwind() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        for failure in ["cancel", "io", "panic"] {
            let dir = tempfile::tempdir().unwrap();
            let mut files = Vec::new();
            for i in 0..6 {
                let path = dir.path().join(format!("run-{i}"));
                write_run(&path, &[[i; 4]], 1).unwrap();
                files.push(TempPath::try_from_path(path).unwrap());
            }
            // Fail in the second group, after one replacement has flushed.
            if failure == "io" {
                std::fs::remove_file(&files[3]).unwrap();
            }
            let calls = AtomicUsize::new(0);
            let interrupt: super::super::InterruptFn = Arc::new(move || {
                if calls.fetch_add(1, Ordering::Relaxed) == 1 {
                    assert_ne!(failure, "panic");
                    return Err(Error::Cancelled);
                }
                Ok(())
            });
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                compact(&mut files, 2, Some(&interrupt))
            }));
            match failure {
                "panic" => assert!(result.is_err()),
                "io" => assert!(matches!(result, Ok(Err(Error::Io(_))))),
                _ => assert!(matches!(result, Ok(Err(Error::Cancelled)))),
            }
            assert!(dir.path().read_dir().unwrap().next().is_none());
        }
    }

    fn keys(n: u64, seed: u64) -> Vec<Key> {
        let mut x = seed;
        let mut v: Vec<Key> = (0..n)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                [x >> 60, (x >> 20) & 0xFF, x & 0xFFFF, 1 << 60]
            })
            .collect();
        v.sort_unstable();
        v
    }

    #[test]
    fn run_writers_match_at_block_boundaries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run");
        let keys = keys(RUN_BLOCK as u64 + 11, 42);
        for len in [0, 1, RUN_BLOCK, keys.len()] {
            let input = &keys[..len];
            let bytes = write_run(&path, input, 2).unwrap();
            let wire = std::fs::read(&path).unwrap();
            assert_eq!(bytes, wire.len() as u64);
            assert_eq!(&wire[..8], MAGIC);
            assert_eq!(&wire[8..16], &(len as u64).to_le_bytes());
            assert_eq!(
                write_run_from(&path, len, 1, &Default::default(), |r, out| out
                    .extend_from_slice(&input[r]))
                .unwrap(),
                bytes
            );
            assert_eq!(std::fs::read(&path).unwrap(), wire);
            assert_eq!(
                write_run_bounded(&path, input, 4096, RUN_BLOCK, Some((0, bytes))).unwrap(),
                bytes
            );
            assert_eq!(std::fs::read(&path).unwrap(), wire);
            let mut writer = RunWriter::create(&path, 4096, RUN_BLOCK, None).unwrap();
            for &key in input {
                writer.push(key).unwrap();
            }
            assert_eq!(writer.finish().unwrap(), (bytes, len as u64));
            assert_eq!(std::fs::read(&path).unwrap(), wire);
        }
    }

    #[test]
    fn run_writers_reject_unknown_or_incomplete_frames() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run");
        let input = keys(2, 42);
        #[cfg(target_pointer_width = "64")]
        assert!(
            write_run_from(
                &path,
                usize::MAX,
                1,
                &Default::default(),
                |_, _| unreachable!()
            )
            .is_err()
        );
        assert!(
            write_run_from(&path, 2, 1, &Default::default(), |_, out| out
                .push(input[0]))
            .is_err()
        );
        write_run(&path, &input, 1).unwrap();
        let wire = std::fs::read(&path).unwrap();
        std::fs::write(&path, &wire[..PREAMBLE as usize]).unwrap();
        assert!(RunReader::open(&path).unwrap().next_block().is_err());
        let mut bad = wire;
        bad[7] += 1;
        std::fs::write(&path, bad).unwrap();
        assert!(matches!(RunReader::open(&path), Err(Error::Corrupt(_))));
        let mut writer = RunWriter::create(&path, 4096, 1, None).unwrap();
        writer.push(input[0]).unwrap();
        drop(writer);
        assert!(matches!(RunReader::open(&path), Err(Error::Corrupt(_))));
        assert!(charged_size(u64::MAX, 1, None).is_err());
        assert!(charged_size(0, 1, Some((u64::MAX, u64::MAX))).is_err());
    }

    #[test]
    fn failed_run_push_cannot_finalize_a_prefix() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("run");
        for overflow in [true, false] {
            let mut writer = RunWriter::create(&path, 4096, 1, None).unwrap();
            writer.push([1; 4]).unwrap();
            if overflow {
                writer.keys = Some(UNFINISHED - 1);
            } else {
                writer.disk_budget = Some((0, writer.bytes));
            }
            assert!(writer.push([2; 4]).is_err());
            // Restoring capacity must not retry a possibly partial write.
            writer.disk_budget = None;
            assert!(writer.finish().is_err());
            assert!(matches!(RunReader::open(&path), Err(Error::Corrupt(_))));
        }
    }

    #[test]
    fn runs_round_trip_and_merge() {
        let dir = tempfile::tempdir().unwrap();
        let a = keys(100_000, 1);
        let b = keys(3, 2);
        let c = keys(RUN_BLOCK as u64, 3);
        let mut all = Vec::new();
        let mut paths = Vec::new();
        for (i, k) in [&a, &b, &c, &Vec::new()].into_iter().enumerate() {
            let p = dir.path().join(format!("r{i}"));
            write_run(&p, k, 1 + i % 3).unwrap();
            paths.push(p);
            all.extend_from_slice(k);
        }
        all.sort_unstable();
        let mut got = Vec::new();
        std::thread::scope(|s| {
            let mut cs: Vec<Cursor> = paths
                .iter()
                .map(|p| Cursor::threaded(s, p.clone()))
                .collect();
            merge(&mut cs, |k| {
                got.push(k);
                Ok(())
            })
            .unwrap();
        });
        assert_eq!(got, all);
        // a damaged run is an error, not a panic
        let p = &paths[0];
        let mut bytes = std::fs::read(p).unwrap();
        bytes.truncate(bytes.len() / 2);
        std::fs::write(p, bytes).unwrap();
        let mut c = vec![Cursor::inline(p).unwrap()];
        assert!(merge(&mut c, |_| Ok(())).is_err());
    }

    #[test]
    fn regroup_default_graph_preserves_wide_values_across_spills() {
        let dir = tempfile::tempdir().unwrap();
        let pool = super::super::BulkWorkers::new(2);
        for budget in [3, 4, 5] {
            let mut rg = Regroup::<2>::new(pool.get().unwrap(), dir.path(), "d", budget, 3, None);
            let mut got = Vec::new();
            let mut emit = |k| {
                got.push(k);
                Ok(())
            };
            for n in (0..4).rev() {
                rg.push([9, u64::MAX, n, crate::id::Id::DEFAULT_GRAPH.0], &mut emit)
                    .unwrap();
            }
            rg.finish(&mut emit).unwrap();
            assert_eq!(
                got,
                std::array::from_fn::<_, 4, _>(|i| [
                    9,
                    u64::MAX,
                    i as u64,
                    crate::id::Id::DEFAULT_GRAPH.0
                ])
            );
            assert_eq!(rg.spilled_bytes > 0, budget <= 4);
        }
    }

    #[test]
    fn regroup_sorts_within_first_column_and_spills() {
        let dir = tempfile::tempdir().unwrap();
        // first column sorted, the rest in any order
        let mut input: Vec<Key> = keys(50_000, 7);
        for k in input.iter_mut() {
            k.swap(1, 2);
        }
        input.sort_by_key(|k| k[0]);
        let mut want = input.clone();
        want.sort_unstable();
        let pool = super::super::BulkWorkers::new(2);
        for budget in [100, 1000, usize::MAX] {
            let mut rg = Regroup::<3>::new(pool.get().unwrap(), dir.path(), "t", budget, 3, None);
            let mut got = Vec::new();
            let mut out = |k: Key| {
                got.push(k);
                Ok(())
            };
            for &k in &input {
                rg.push(k, &mut out).unwrap();
            }
            rg.finish(&mut out).unwrap();
            assert_eq!(got, want, "budget {budget}");
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn overlapped_regroup_matches_the_serial_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut input: Vec<Key> = keys(50_000, 7);
        for (i, k) in input.iter_mut().enumerate() {
            k.swap(1, 2);
            // many small groups after the large ones
            if i % 5 == 0 {
                k[0] = 100 + (i / 15) as u64;
            }
        }
        input.sort_by_key(|k| k[0]);
        let pool = super::super::BulkWorkers::new(2);
        for budget in [1, 100, 1000, 4000, usize::MAX] {
            // Tiny budgets spill every group, so they get less input.
            let n = if budget == 1 { 300 } else { input.len() };
            let mut want = input[..n].to_vec();
            want.sort_unstable();
            let mut rg = Regroup::<3>::new(pool.get().unwrap(), dir.path(), "t", budget, 3, None);
            let mut got = Vec::new();
            rg.overlapped(
                |add| input[..n].iter().try_for_each(|&k| add(k)),
                |k| {
                    got.push(k);
                    Ok(())
                },
            )
            .unwrap();
            assert!(got == want, "budget {budget}");
            assert_eq!(rg.spilled_bytes > 0, budget <= 1000);
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn overlapped_regroup_bounds_the_queue_of_single_row_groups() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let dir = tempfile::tempdir().unwrap();
        let pool = super::super::BulkWorkers::new(2);
        let budget = 200;
        let most = budget / (4 + Group::<2>::QUEUED);
        let mut rg = Regroup::<2>::new(pool.get().unwrap(), dir.path(), "q", budget, 3, None);
        let emitted = AtomicUsize::new(0);
        let mut longest = 0;
        rg.overlapped(
            |add| {
                for i in 0..5000 {
                    add([i as u64, 1, 2, crate::id::Id::DEFAULT_GRAPH.0])?;
                    // The current group is not queued, and one group is being emitted.
                    longest = longest.max(i - emitted.load(Ordering::SeqCst));
                }
                Ok(())
            },
            |k| {
                if k[0] == 0 {
                    // The feeding side fills the queue meanwhile.
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
                emitted.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(emitted.into_inner(), 5000);
        assert!(longest <= most + 1, "{longest} groups of {most}");
        assert_eq!(rg.spilled_bytes, 0);
    }

    #[test]
    fn overlapped_regroup_stops_on_errors_of_either_side() {
        let dir = tempfile::tempdir().unwrap();
        let pool = super::super::BulkWorkers::new(2);
        let input: Vec<Key> = (0..4000).map(|i| [i / 100, i % 7, i, 1 << 60]).collect();
        let mut rg = Regroup::<3>::new(pool.get().unwrap(), dir.path(), "t", 50, 3, None);
        // The error of the emitter replaces the refusal that the feeding side sees.
        let mut emitted = 0;
        let err = rg.overlapped(
            |add| input.iter().try_for_each(|&k| add(k)),
            |_| {
                emitted += 1;
                if emitted == 150 {
                    return Err(Error::invalid("full disk"));
                }
                Ok(())
            },
        );
        assert!(err.unwrap_err().to_string().contains("full disk"));
        drop(rg);
        let mut rg = Regroup::<3>::new(pool.get().unwrap(), dir.path(), "u", 50, 3, None);
        let err = rg.overlapped(
            |add| {
                input[..250].iter().try_for_each(|&k| add(k))?;
                Err(Error::invalid("damaged run"))
            },
            |_| Ok(()),
        );
        assert!(err.unwrap_err().to_string().contains("damaged run"));
        drop(rg);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn merges_with_and_without_reader_threads_agree() {
        let dir = tempfile::tempdir().unwrap();
        for n in [1, 2, 3, MAX_READERS, MAX_READERS + 1] {
            let mut want = Vec::new();
            let files: Vec<TempPath> = (0..n)
                .map(|i| {
                    let rows = keys(RUN_BLOCK as u64 / 2 + 3000 * i as u64, 11 + i as u64);
                    want.extend_from_slice(&rows);
                    let path = dir.path().join(format!("run-{i}"));
                    write_run(&path, &rows, 1).unwrap();
                    TempPath::try_from_path(path).unwrap()
                })
                .collect();
            want.sort_unstable();
            for threads in [false, true] {
                let mut got = Vec::new();
                std::thread::scope(|s| {
                    let mut cursors = cursors(s, &files, threads).unwrap();
                    let ahead = cursors
                        .iter()
                        .filter(|c| matches!(c.src, Source::Thread(_)));
                    let expected = if threads && n <= MAX_READERS { n } else { 0 };
                    assert_eq!(ahead.count(), expected);
                    merge(&mut cursors, |k| {
                        got.push(k);
                        Ok(())
                    })
                    .unwrap();
                });
                assert!(got == want, "{n} runs, threads {threads}");
            }
        }
    }

    /// A column of the format tests and its zig-zag delta varints, from 0, which the
    /// index's column frames pin as well.
    const PINNED: [u64; 6] = [5, 3, 3, 200, 0, u64::MAX];
    const PINNED_VARINTS: [u8; 8] = [0x0a, 0x03, 0x00, 0x8a, 0x03, 0x8f, 0x03, 0x01];

    #[test]
    fn run_block_bytes_are_pinned() {
        let rows: Vec<Key> = PINNED
            .iter()
            .chain(&[1 << 63])
            .map(|&v| [v, v, v, v])
            .collect();
        let block = encode_block(&rows).unwrap();
        let u32_at = |i: usize| u32::from_le_bytes(block[i..i + 4].try_into().unwrap()) as usize;
        assert_eq!(u32_at(0), rows.len());
        // the step from u64::MAX to 1 << 63 takes the ten bytes of a 64-bit varint
        let mut want = PINNED_VARINTS.to_vec();
        want.extend([0xfd, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x01]);
        let mut at = HEADER;
        for c in 0..4 {
            let len = u32_at(4 + 4 * c);
            let col = &block[at..at + len];
            assert_eq!(
                u32::from_le_bytes(col[..4].try_into().unwrap()) as usize,
                want.len()
            );
            let mut raw = Vec::new();
            codec::decompress(&col[4..], want.len(), &mut raw, "run").unwrap();
            assert_eq!(raw, want, "column {c}");
            at += len;
        }
        assert_eq!(at, block.len());
        let mut keys = vec![[0u64; 4]; rows.len()];
        let mut raw = Vec::new();
        let mut at = HEADER;
        for c in 0..4 {
            let len = u32_at(4 + 4 * c);
            decode_column(&block[at..at + len], c, &mut keys, &mut raw).unwrap();
            at += len;
        }
        assert_eq!(keys, rows);
    }

    #[test]
    fn damaged_run_columns_are_errors() {
        let rows: Vec<Key> = PINNED.iter().map(|&v| [v, v, v, v]).collect();
        let column = |raw: &[u8]| {
            let mut out = (raw.len() as u32).to_le_bytes().to_vec();
            out.extend(codec::compress(raw).unwrap());
            out
        };
        let decode = |bytes: &[u8]| {
            let mut keys = vec![[0u64; 4]; rows.len()];
            let mut raw = Vec::new();
            decode_column(bytes, 0, &mut keys, &mut raw).map(|()| keys)
        };
        let whole = decode(&column(&PINNED_VARINTS)).unwrap();
        assert!(whole.iter().zip(&rows).all(|(k, r)| k[0] == r[0]));
        let mut long = PINNED_VARINTS.to_vec();
        long.push(0);
        let mut open = PINNED_VARINTS.to_vec();
        *open.last_mut().unwrap() |= 0x80;
        let mut overlong = PINNED_VARINTS[..5].to_vec();
        overlong.extend([0xff; 11]);
        for (what, raw) in [
            ("too few values", &PINNED_VARINTS[..7]),
            ("a value left over", &long[..]),
            ("an unterminated varint", &open[..]),
            ("a varint past 64 bits", &overlong[..]),
        ] {
            let err = decode(&column(raw)).unwrap_err().to_string();
            assert!(err.contains("run block column"), "{what}: {err}");
        }
        // a length prefix larger than the rows' varints can take
        let mut big = column(&PINNED_VARINTS);
        big[..4].copy_from_slice(&1000u32.to_le_bytes());
        assert!(decode(&big).is_err());
    }

    #[test]
    fn run_column_rejects_overflowing_delta_varints() {
        let frame = |terminal| {
            let mut raw = [0xff; 10];
            raw[9] = terminal;
            let mut frame = 10u32.to_le_bytes().to_vec();
            frame.extend(codec::compress(&raw).unwrap());
            frame
        };
        let rows = [[0, 0, 1 << 63, u64::MAX]];
        let block = encode_block(&rows).unwrap();
        let u32_at = |i: usize| u32::from_le_bytes(block[i..i + 4].try_into().unwrap()) as usize;
        let mut decoded = [[0u64; 4]];
        let mut raw = Vec::new();
        let mut at = HEADER;
        for c in 0..4 {
            let len = u32_at(4 + 4 * c);
            if c == 2 {
                assert_eq!(&block[at..at + len], frame(1).as_slice());
            }
            decode_column(&block[at..at + len], c, &mut decoded, &mut raw).unwrap();
            at += len;
        }
        assert_eq!(decoded, rows);

        let mut keys = [[0u64; 4]];
        decode_column(&frame(1), 2, &mut keys, &mut raw).unwrap();
        assert_eq!(keys, [[0, 0, 1 << 63, 0]]);
        decode_column(&frame(0), 2, &mut keys, &mut raw).unwrap();
        assert_eq!(keys, [[0, 0, 3u64 << 62, 0]]);
        for byte in (2u8..=0x7f).chain([0x80, 0xff]) {
            let result = decode_column(&frame(byte), 2, &mut keys, &mut raw);
            assert!(matches!(result, Err(Error::Corrupt(_))), "byte {byte:#x}");
        }
    }

    #[test]
    fn run_reader_verifies_exact_expected_row_count() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("multi-block.bin");
        let total = RUN_BLOCK + 17;
        let keys: Vec<Key> = (0..total as u64).map(|i| [1, i, 2, i * 3]).collect();
        let block1_len = PREAMBLE + encode_block(&keys[..RUN_BLOCK]).unwrap().len() as u64;
        let full_bytes = write_run(&path, &keys, 1).unwrap();
        assert!(full_bytes > block1_len);

        // Exact expected length succeeds.
        let mut cursor =
            Cursor::inline_with_bounds(&path, 4096, RUN_BLOCK, Some(total as u64)).unwrap();
        let mut seen = 0u64;
        while cursor.next().unwrap().is_some() {
            seen += 1;
        }
        assert_eq!(seen, total as u64);

        // Extra rows beyond expected_len fail with InvalidData.
        let mut cursor =
            Cursor::inline_with_bounds(&path, 4096, RUN_BLOCK, Some(RUN_BLOCK as u64)).unwrap();
        let mut err = None;
        loop {
            match cursor.next() {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        assert!(
            matches!(err, Some(Error::Io(ref io_err)) if io_err.kind() == std::io::ErrorKind::InvalidData),
            "expected InvalidData on extra rows, got {err:?}"
        );

        // Truncate right at the block-1 boundary: EOF before expected_len must fail with UnexpectedEof.
        let f = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        f.set_len(block1_len).unwrap();
        drop(f);

        let mut cursor =
            Cursor::inline_with_bounds(&path, 4096, RUN_BLOCK, Some(total as u64)).unwrap();
        let mut seen = 0u64;
        let mut err = None;
        loop {
            match cursor.next() {
                Ok(Some(_)) => seen += 1,
                Ok(None) => break,
                Err(e) => {
                    err = Some(e);
                    break;
                }
            }
        }
        assert_eq!(seen, RUN_BLOCK as u64);
        assert!(
            matches!(err, Some(Error::Io(ref io_err)) if io_err.kind() == std::io::ErrorKind::UnexpectedEof),
            "expected UnexpectedEof on block-boundary truncation, got {err:?}"
        );
    }

    #[test]
    fn run_reader_rejects_corrupted_huge_column_length_before_allocating() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("huge-col.bin");
        // Valid row count (4) with absurd column-0 length (u32::MAX) and zero payload bytes.
        let mut head = [0u8; HEADER];
        head[0..4].copy_from_slice(&4u32.to_le_bytes());
        head[4..8].copy_from_slice(&u32::MAX.to_le_bytes());
        head[8..12].copy_from_slice(&4u32.to_le_bytes());
        head[12..16].copy_from_slice(&4u32.to_le_bytes());
        head[16..20].copy_from_slice(&4u32.to_le_bytes());
        std::fs::write(
            &path,
            [MAGIC.as_slice(), &4u64.to_le_bytes(), &head].concat(),
        )
        .unwrap();

        let mut reader = RunReader::open(&path).unwrap();
        let err = reader.next_block().unwrap_err();
        assert!(
            matches!(err, Error::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::InvalidData),
            "expected InvalidData on huge column length, got {err:?}"
        );

        // Too-small column length (< 4 bytes) is also rejected with InvalidData.
        head[4..8].copy_from_slice(&3u32.to_le_bytes());
        std::fs::write(
            &path,
            [MAGIC.as_slice(), &4u64.to_le_bytes(), &head].concat(),
        )
        .unwrap();
        let mut reader = RunReader::open(&path).unwrap();
        let err = reader.next_block().unwrap_err();
        assert!(
            matches!(err, Error::Io(ref io_err) if io_err.kind() == std::io::ErrorKind::InvalidData),
            "expected InvalidData on undersized column length, got {err:?}"
        );
    }

    #[test]
    fn working_set_estimates_include_codec_encoder_overhead() {
        let block_rows = 16usize;
        let io_buf = 4096usize;
        let max_raw = block_rows * 10;
        let max_raw_cap = max_raw.next_power_of_two();
        let max_comp = codec::max_compressed_size(max_raw);
        let max_col = 4 + max_comp;
        let without_encoder_ws = max_raw_cap + 4 * max_col + max_comp;

        let scratch = encode_block_scratch_bytes(block_rows);
        assert_eq!(
            scratch,
            without_encoder_ws + codec::encoder_working_set_bytes(),
            "encode_block_scratch_bytes must include codec encoder internal working set"
        );
        #[cfg(not(feature = "zstd"))]
        assert_eq!(scratch - without_encoder_ws, 16 * 1024);

        let writer_ws = run_writer_working_set_bytes(block_rows, io_buf);
        assert_eq!(writer_ws, io_buf + block_rows * size_of::<Key>() + scratch);
    }

    #[cfg(feature = "zstd")]
    #[test]
    fn bounded_run_writer_and_scoped_decoder_release_zstd_contexts_on_drop() {
        std::thread::spawn(|| {
            let dir = tempfile::tempdir().unwrap();
            let sample = keys(256, 17);

            assert_eq!(codec::live_thread_encoders(), 0);
            assert_eq!(codec::live_thread_decoders(), 0);
            assert!(!codec::thread_local_encoder_live());
            assert!(!codec::thread_local_decoder_live());

            // 1. `write_run_bounded` drops its encoder before returning.
            let p1 = dir.path().join("bounded.bin");
            write_run_bounded(&p1, &sample, 4096, 64, None).unwrap();
            assert_eq!(codec::live_thread_encoders(), 0);
            assert!(!codec::thread_local_encoder_live());

            // 2. `RunWriter` holds one encoder while live and releases it on finish or drop.
            let p2 = dir.path().join("writer.bin");
            {
                let mut w = RunWriter::create(&p2, 4096, 64, None).unwrap();
                assert_eq!(codec::live_thread_encoders(), 1);
                for &k in &sample {
                    w.push(k).unwrap();
                }
                w.finish().unwrap();
            }
            assert_eq!(codec::live_thread_encoders(), 0);
            assert!(!codec::thread_local_encoder_live());

            let p3 = dir.path().join("writer-dropped.bin");
            {
                let mut w = RunWriter::create(&p3, 4096, 64, None).unwrap();
                assert_eq!(codec::live_thread_encoders(), 1);
                w.push(sample[0]).unwrap();
                // Drop without calling `finish()`.
            }
            assert_eq!(codec::live_thread_encoders(), 0);
            assert!(!codec::thread_local_encoder_live());

            // 3. `Cursor::next_with_decoder` uses only the caller's scoped `BlockDecoder`.
            let mut got = Vec::new();
            {
                let mut dec = codec::BlockDecoder::new().unwrap();
                assert_eq!(codec::live_thread_decoders(), 1);
                let mut cur =
                    Cursor::inline_with_bounds(&p2, 4096, 64, Some(sample.len() as u64)).unwrap();
                while let Some(k) = cur.next_with_decoder(&mut dec).unwrap() {
                    got.push(k);
                }
                assert!(!codec::thread_local_decoder_live());
            }
            assert_eq!(got, sample);
            assert_eq!(codec::live_thread_decoders(), 0);
            assert!(!codec::thread_local_decoder_live());
        })
        .join()
        .unwrap();
    }

    /// A measurement of the delta coding of run blocks and index columns, not a check.
    /// `DELTA_BENCH_CASE` picks `run-encode`, `run-decode`, `index-encode` or
    /// `index-decode`, and `DELTA_BENCH_REPS` (default 20) the counted passes over 2^20
    /// sorted keys. Each pass's time goes to stdout. Instruction counts come from
    /// `perf stat -e instructions:u` on runs with the default and with 0 passes, whose
    /// difference is the passes alone. Run with `cargo test --release -p sparkles-core
    /// --lib builder::runs::tests::delta_coder_bench -- --ignored --nocapture --exact`.
    #[test]
    #[ignore]
    fn delta_coder_bench() {
        let case = std::env::var("DELTA_BENCH_CASE").unwrap_or_else(|_| "run-decode".into());
        let reps: usize = std::env::var("DELTA_BENCH_REPS")
            .ok()
            .map_or(20, |v| v.parse().unwrap());
        // sorted keys of a permutation: a dense first column, a few hundred values in
        // the second, a wide third and a constant fourth
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        let mut all: Vec<Key> = (0..1u64 << 20)
            .map(|_| {
                x = x
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                [x >> 47, (x >> 20) & 0x1FF, x & 0xFFFF_FFFF, 7]
            })
            .collect();
        all.sort_unstable();
        let blocks: Vec<&[Key]> = all.chunks(RUN_BLOCK).collect();
        let columns: Vec<[Vec<u64>; 4]> = blocks
            .iter()
            .map(|b| std::array::from_fn(|c| b.iter().map(|k| k[c]).collect()))
            .collect();
        let run_blocks: Vec<Vec<u8>> = blocks.iter().map(|b| encode_block(b).unwrap()).collect();
        let mut scratch = Vec::new();
        let frames: Vec<[Vec<u8>; 4]> = columns
            .iter()
            .map(|cols| {
                std::array::from_fn(|c| crate::index::encode_column(&cols[c], &mut scratch))
            })
            .collect();
        let mut keys = vec![[0u64; 4]; RUN_BLOCK];
        let mut out = vec![0u64; RUN_BLOCK];
        let mut raw = Vec::new();
        let mut sum = 0u64;
        for rep in 0..reps {
            let t = std::time::Instant::now();
            match case.as_str() {
                "run-encode" => {
                    for b in &blocks {
                        sum += encode_block(b).unwrap().len() as u64;
                    }
                }
                "run-decode" => {
                    for (b, enc) in blocks.iter().zip(&run_blocks) {
                        let keys = &mut keys[..b.len()];
                        let mut at = HEADER;
                        for c in 0..4 {
                            let len =
                                u32::from_le_bytes(enc[4 + 4 * c..8 + 4 * c].try_into().unwrap())
                                    as usize;
                            decode_column(&enc[at..at + len], c, keys, &mut raw).unwrap();
                            at += len;
                        }
                        sum = sum.wrapping_add(keys[keys.len() - 1][2]);
                    }
                }
                "index-encode" => {
                    for cols in &columns {
                        for col in cols {
                            sum += crate::index::encode_column(col, &mut scratch).len() as u64;
                        }
                    }
                }
                "index-decode" => {
                    for (cols, fs) in columns.iter().zip(&frames) {
                        let out = &mut out[..cols[0].len()];
                        for f in fs {
                            crate::index::decode_frame_into(f, out).unwrap();
                            sum = sum.wrapping_add(out[out.len() - 1]);
                        }
                    }
                }
                other => panic!("unknown DELTA_BENCH_CASE {other}"),
            }
            let ns = t.elapsed().as_nanos() as f64 / all.len() as f64;
            println!("{case} pass {rep}: {ns:.3} ns/key");
        }
        println!("{case} checksum {sum}");
    }

    #[test]
    fn run_roundtrip_and_loser_tree_merge_k_ways() {
        let dir = tempfile::tempdir().unwrap();
        for k in [1usize, 2, 3, 5, 8, 17] {
            let mut expected = Vec::new();
            let mut cursors = Vec::new();
            for r in 0..k {
                let mut rows: Vec<Key> = if r == k / 2 && k >= 3 {
                    // Include an empty run to exercise sentinel handling in the tree.
                    Vec::new()
                } else {
                    (0..200u64)
                        .map(|i| {
                            let s = (i * (r as u64 + 1)) % 150;
                            let p = r as u64 % 5;
                            let o = i + (r as u64 % 3);
                            [s, p, o, 0]
                        })
                        .collect()
                };
                rows.sort_unstable();
                rows.dedup();
                expected.extend(rows.iter().copied());
                let path = dir.path().join(format!("run-k{k}-r{r}.run"));
                if r % 2 == 0 {
                    write_run(&path, &rows, 2).unwrap();
                } else {
                    write_run_from(&path, rows.len(), 2, &Default::default(), |range, out| {
                        out.extend_from_slice(&rows[range]);
                    })
                    .unwrap();
                }
                cursors.push(Cursor::inline(&path).unwrap());
            }
            expected.sort_unstable();
            let mut got = Vec::new();
            merge(&mut cursors, |row| {
                got.push(row);
                Ok(())
            })
            .unwrap();
            assert_eq!(got, expected, "mismatch for k={k}");
        }
    }
}
