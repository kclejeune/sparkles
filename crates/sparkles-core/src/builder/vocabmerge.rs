//! Small merges split the key space into parallel ranges. Larger merges use
//! bounded passes with the source of each key encoded in scratch runs. The
//! final pass streams directly into the vocabulary and a disk-backed map.
//!
//! Each batch's partial vocabulary is a file of its sorted distinct keys in blocks (see
//! [`write_partial`]), with a sample of every [`SAMPLE_EVERY`]th key and the byte offset
//! of its block kept in memory. Keys taken from the samples split the key space into
//! ranges, and workers claim short runs of consecutive ranges. Each worker seeks every batch file to
//! its first key, merges the keys of each range, keeps the distinct ones
//! front-coded, and writes each batch key's id, in rank order, to the map file (see
//! [`Maps`]). The ranges are appended to the vocabulary in key order as they complete.
//!
//! A range is about [`RANGE_BYTES`] of partial vocabulary, so that it can wait in
//! memory until the ranges before it are appended. The ranges wait in memory as long as
//! they hold at most [`RANGE_MEMORY`] together. A range that would go past that writes its
//! keys to a file instead.

mod multipass;

use super::codec;
use super::iostat::{Tmp, TmpBytes};
use super::memory::{self, BuildPlan, MIB};
use super::positional::Positioned;
use crate::builder::VocabCodec;
use crate::error::{Error, Result};
use crate::format6::writer::full::{Full, Vocabulary};
use crate::index::read_varint_checked;
use crate::vocab::{VocabWriter, fsst, write_varint};
use parking_lot::Mutex;
use sparkles_budget::{MemoryLease, ParentHandle};
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};

/// A sequential pass never needs more than this many input files.
const MAX_INPUTS: usize = 64;
/// One shared file per nonempty partial, independent of the worker count.
/// Larger builds or hosts with a lower descriptor limit use bounded passes.
const MAX_RANGE_INPUTS: usize = 2048;
const FILE_HEADROOM: u64 = 256;
/// Every this many keys of a partial vocabulary, a sample is kept.
pub(super) const SAMPLE_EVERY: u64 = 4096;
/// Keys per block of a partial vocabulary at most.
const BLOCK_KEYS: u64 = 256;
/// A block of a partial vocabulary ends once its keys take this many bytes front-coded.
/// This bounds the memory of a merge, which holds one decoded block per batch and range.
const BLOCK_BYTES: usize = 16 << 10;
/// Map entries buffered per batch before they are written.
const MAP_BUF: usize = 4096;
/// Read consecutive records together, without fetching other batches' bytes.
const MAP_TILE: usize = 64 << 10;
/// Bytes of map records a range collects before it appends them to the map file.
const MAP_FLUSH: usize = 1 << 20;
/// Bytes of partial vocabularies per range of the merge, about.
const RANGE_BYTES: u64 = 8 << 20;
/// The most ranges a merge splits the keys into.
const MAX_RANGES: usize = 4096;
/// Share of the build budget for queued and active merged ranges, in MiB.
const RANGE_MEMORY: usize = 384;
/// A range takes memory from [`RANGE_MEMORY`] in steps of this many bytes.
const RANGE_STEP: u64 = 1 << 20;

/// Restart points can outnumber the samples used to train the FSST tables.
#[derive(Clone)]
pub(super) struct Sample {
    rank: u64,
    offset: u64,
    key: Box<[u8]>,
    train: bool,
}

/// Preserve the original 2 MiB allowance for descriptors and FSST samples.
/// Concurrent flushes decide eligibility in the same lock as the byte charge.
pub(super) struct Metadata {
    pub(super) lease: MemoryLease,
    training_left: u64,
}

impl Metadata {
    pub(super) fn new(lease: MemoryLease) -> Self {
        Self {
            training_left: (2u64 << 20).saturating_sub(lease.bytes()),
            lease,
        }
    }
}

/// One batch's partial vocabulary.
pub(super) struct Partial {
    pub voc: PathBuf,
    pub keys: u64,
    /// the size of the file
    pub bytes: u64,
    pub max_key: usize,
    pub samples: Vec<Sample>,
}

/// Write the sorted distinct `keys` of a batch as a partial vocabulary. Returns its
/// samples and its size in bytes.
///
/// The file is a sequence of blocks of at most [`BLOCK_KEYS`] keys. A block holds its
/// keys front-coded (the length of the prefix shared with the previous key of the
/// block and the length of the rest, as varints, then the rest), compressed with
/// [`BlockCodec`]. It is written as its compressed and its decompressed length (two
/// `u32`) followed by the compressed bytes. A block starts at every [`SAMPLE_EVERY`]th
/// key, so that a merge can start reading at a sample.
pub(super) fn write_partial<'a>(
    path: &Path,
    keys: impl Iterator<Item = &'a [u8]>,
    metadata: &Mutex<Metadata>,
    sample_budget: u64,
    disk: &super::ParseDisk,
) -> Result<(Vec<Sample>, u64, usize)> {
    // Batch descriptors persist into sorting. Samples, their quantile
    // pointers and training offsets persist through the vocabulary merge.
    {
        let mut meta = metadata.lock();
        meta.lease.try_grow(512).map_err(memory::refused)?;
        meta.training_left = meta.training_left.saturating_sub(512);
    }
    let mut max_key = 0;
    let mut w = BufWriter::with_capacity(1 << 20, File::create(path)?);
    let mut samples = Vec::new();
    let mut raw = Vec::new();
    let mut comp = Vec::new();
    let mut prev: &[u8] = &[];
    let mut in_block = 0u64;
    let mut offset = 0u64;
    for (rank, k) in keys.enumerate() {
        max_key = max_key.max(k.len());
        let rank = rank as u64;
        let sample = rank.is_multiple_of(SAMPLE_EVERY);
        if in_block > 0 && (sample || in_block == BLOCK_KEYS || raw.len() >= BLOCK_BYTES) {
            offset += write_block(&mut w, &raw, &mut comp, disk)?;
            raw.clear();
            in_block = 0;
        }
        if sample {
            let cost = 128 + k.len() as u64;
            let mut meta = metadata.lock();
            // A long key may fit only as a restart. Leave the remaining
            // training bytes available for later, shorter keys.
            let train = cost <= meta.training_left;
            let room = sample_budget.saturating_sub(meta.lease.bytes());
            if train || cost <= room.saturating_sub(meta.training_left) {
                meta.lease.try_grow(cost).map_err(memory::refused)?;
                if train {
                    meta.training_left -= cost;
                }
                samples.push(Sample {
                    rank,
                    offset,
                    key: k.into(),
                    train,
                });
            }
        }
        let shared = if in_block == 0 {
            0
        } else {
            prev.iter().zip(k).take_while(|(a, b)| a == b).count()
        };
        write_varint(&mut raw, shared as u64);
        write_varint(&mut raw, (k.len() - shared) as u64);
        raw.extend_from_slice(&k[shared..]);
        prev = k;
        in_block += 1;
    }
    if in_block > 0 {
        offset += write_block(&mut w, &raw, &mut comp, disk)?;
    }
    w.flush()?;
    Ok((samples, offset, max_key))
}

fn write_block(
    w: &mut impl Write,
    raw: &[u8],
    comp: &mut Vec<u8>,
    disk: &super::ParseDisk,
) -> Result<u64> {
    codec::compress_into(raw, comp)?;
    disk.admit(8 + comp.len() as u64)?;
    let length =
        |n| u32::try_from(n).map_err(|_| Error::invalid("partial vocabulary block too large"));
    w.write_all(&length(comp.len())?.to_le_bytes())?;
    w.write_all(&length(raw.len())?.to_le_bytes())?;
    w.write_all(comp)?;
    Ok(8 + comp.len() as u64)
}

/// Where some map entries of a batch are: their range and their bytes in the map file.
struct MapRecord {
    range: usize,
    offset: u64,
    len: u32,
    count: u32,
}

enum Directory {
    Ranges(Vec<Vec<MapRecord>>),
    // End of the last record for each batch. Each record links to its predecessor.
    Linked { ends: Vec<u64> },
}

/// The maps of all batches from the rank of a key in its batch to the key's global id.
///
/// While a range merges, it buffers the ids of each batch's keys in the range and
/// encodes them as records of up to [`MAP_BUF`] ids: the first id within the range as a
/// varint, then the difference of each id to the one before. A batch's ids increase with
/// its ranks, so most differences take a byte or two. The ranges append their records
/// to one map file, and the records of each batch are kept in memory in rank order.
pub(super) struct Maps {
    path: PathBuf,
    file: Positioned,
    disk: super::ParseDisk,
    bytes: u64,
    /// per batch, its records in rank order
    directory: Directory,
    /// The first global id of each range followed by the final term count.
    starts: Vec<u64>,
    read_pool: ParentHandle,
    #[cfg(test)]
    reads: AtomicUsize,
}

impl Maps {
    /// The output lease stays with the caller through batch translation. The
    /// tile is released immediately after reading the last record.
    pub(super) fn read_with_room(
        &self,
        part: usize,
        keys: u64,
        hot: u64,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<(Vec<u64>, MemoryLease)> {
        let bad = || Error::Corrupt("vocabulary map record".into());

        let bytes = keys
            .checked_add(hot)
            .and_then(|n| n.checked_mul(8))
            .filter(|&n| n <= isize::MAX as u64)
            .ok_or_else(bad)?;
        check()?;
        let grant = self.read_pool.reserve(bytes).map_err(memory::refused)?;
        let mut out = Vec::with_capacity(bytes as usize / 8);
        let mut records = match &self.directory {
            Directory::Ranges(records) => records.get(part).ok_or_else(bad)?.as_slice(),
            Directory::Linked { ends } => {
                let end = *ends.get(part).ok_or_else(bad)?;
                out.resize(keys as usize, 0);
                self.read_linked(end, &mut out, check)?;
                return Ok((out, grant));
            }
        };
        let mut tile = self.read_pool.reserve(0).map_err(memory::refused)?;
        let mut buf = Vec::new();
        while let Some(first) = records.first() {
            check()?;
            let mut len = 0;
            let mut count = 0;
            for r in records {
                if r.len == 0
                    || r.len as usize > MAP_TILE
                    || r.count == 0
                    || r.count as usize > MAP_BUF
                {
                    return Err(bad());
                }
                if first.offset.checked_add(len as u64) != Some(r.offset)
                    || len + r.len as usize > MAP_TILE
                {
                    break;
                }
                len += r.len as usize;
                count += 1;
            }
            if len > buf.capacity() {
                let old = tile.bytes();
                tile.try_grow(len as u64).map_err(memory::refused)?;
                buf.reserve_exact(len - buf.len());
                tile.shrink(old).map_err(memory::refused)?;
            }
            buf.resize(len, 0);
            self.file.read_exact_at(&mut buf, first.offset)?;
            #[cfg(test)]
            self.reads.fetch_add(1, Ordering::Relaxed);
            let mut tile_data = buf.as_slice();
            for r in &records[..count] {
                check()?;
                let (data, tail) = tile_data.split_at(r.len as usize);
                tile_data = tail;
                let &[start, end] = self
                    .starts
                    .get(r.range..)
                    .and_then(|rest| rest.first_chunk::<2>())
                    .ok_or_else(bad)?;
                let (mut pos, mut id) = (0, 0u64);
                if (out.len() as u64)
                    .checked_add(u64::from(r.count))
                    .is_none_or(|n| n > keys)
                {
                    return Err(bad());
                }
                for _ in 0..r.count {
                    let v = read_varint_checked(data, &mut pos).ok_or_else(bad)?;
                    id = id.checked_add(v).ok_or_else(bad)?;
                    let global = start.checked_add(id).ok_or_else(bad)?;
                    // Only the first id of a record is absolute. The prior
                    // output also covers record, tile and range boundaries.
                    if global >= end || out.last().is_some_and(|&prev| global <= prev) {
                        return Err(bad());
                    }
                    out.push(global);
                }
                if pos != data.len() {
                    return Err(bad());
                }
            }
            records = &records[count..];
        }
        if out.len() as u64 != keys {
            return Err(bad());
        }
        Ok((out, grant))
    }

    /// Delete the map file.
    pub(super) fn remove(self) -> Result<()> {
        drop(self.file);
        std::fs::remove_file(self.path)?;
        self.disk.release(self.bytes);
        Ok(())
    }
}

/// The map file the ranges append to, and its length.
struct MapFile {
    output: Mutex<(BufWriter<File>, u64)>,
    disk: super::ParseDisk,
}

/// The distinct keys of a range, front-coded.
enum RangeKeys {
    /// in memory, holding this many bytes of [`RANGE_MEMORY`]
    Memory(Vec<u8>, MemoryLease),
    File(PathBuf, u64),
}

/// What a range of the merge produced.
struct RangeOut {
    terms: u64,
    keys: RangeKeys,
    /// the batch of each of its map records
    records: Vec<(usize, MapRecord)>,
}

/// Keep one short run per worker and one ready for the next free worker.
/// Read replies in dispatch order, so even a stalled first range cannot
/// leave the rest of the vocabulary waiting in memory or spill files.
fn ordered_ranges<S: Default, T: Send>(
    ranges: usize,
    workers: usize,
    merge: impl Fn(&mut S, usize, bool) -> Result<T> + Sync,
    mut append: impl FnMut(usize, T) -> Result<()>,
) -> Result<()> {
    let run = if ranges >= 2 * workers { 2 } else { 1 };
    let closed = || Error::Corrupt("a vocabulary range was not merged".into());
    std::thread::scope(|scope| {
        let (dispatch, jobs) = mpsc::channel::<(std::ops::Range<usize>, mpsc::Sender<Result<T>>)>();
        let jobs = Arc::new(Mutex::new(jobs));
        for _ in 0..workers {
            let jobs = jobs.clone();
            let merge = &merge;
            scope.spawn(move || {
                let mut state = S::default();
                let mut next = None;
                loop {
                    // Release the queue lock before doing any file work.
                    let job = jobs.lock().recv();
                    let Ok((claim, reply)) = job else { return };
                    for r in claim {
                        let out = merge(&mut state, r, next != Some(r));
                        let failed = out.is_err();
                        if reply.send(out).is_err() || failed {
                            return;
                        }
                        next = Some(r + 1);
                    }
                }
            });
        }
        let mut pending = VecDeque::new();
        let mut first = 0;
        loop {
            while first < ranges && pending.len() <= workers {
                let claim = first..(first + run).min(ranges);
                first = claim.end;
                let (reply, results) = mpsc::channel();
                dispatch
                    .send((claim.clone(), reply))
                    .map_err(|_| closed())?;
                pending.push_back((claim, results));
            }
            let Some((claim, results)) = pending.pop_front() else {
                return Ok(());
            };
            for r in claim {
                append(r, results.recv().map_err(|_| closed())??)?;
            }
        }
    })
}

/// Share one descriptor across every range reading a given partial. Open
/// the whole set before emitting anything so a tight file limit can still
/// select the sequential merge without rebuilding the vocabulary.
struct RangeFile {
    part: usize,
    file: Arc<Positioned>,
}

fn descriptor_limit(e: &std::io::Error) -> bool {
    #[cfg(unix)]
    {
        matches!(e.raw_os_error(), Some(libc::EMFILE | libc::ENFILE))
    }
    #[cfg(windows)]
    {
        e.raw_os_error() == Some(4) // ERROR_TOO_MANY_OPEN_FILES
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = e;
        false
    }
}

fn range_files(
    parts: &[Partial],
    inputs: usize,
    workers: usize,
    map_path: &Path,
    check: &dyn Fn() -> Result<()>,
) -> Result<Option<(Vec<RangeFile>, File)>> {
    if inputs > MAX_RANGE_INPUTS
        || crate::disk::ensure_open_files(FILE_HEADROOM + inputs as u64).is_err()
    {
        return Ok(None);
    }
    let mut files = Vec::with_capacity(inputs);
    for (part, p) in parts.iter().enumerate().filter(|(_, p)| p.keys != 0) {
        check()?;
        let file = match File::open(&p.voc) {
            Ok(file) => file,
            Err(e) if descriptor_limit(&e) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        files.push(RangeFile {
            part,
            file: Arc::new(Positioned::new(file)),
        });
    }
    // The process limit includes descriptors already in use. Open the real
    // map before dispatch, while all inputs are held and fallback is possible.
    let output = match File::create(map_path) {
        Ok(file) => file,
        Err(e) if descriptor_limit(&e) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // Even a single batch can spill. Probe for simultaneous range spills,
    // their reader and vocabulary output before starting the workers.
    let mut spare = Vec::with_capacity(workers + 8);
    for _ in 0..workers + 8 {
        match output.try_clone() {
            Ok(file) => spare.push(file),
            Err(e) if descriptor_limit(&e) => return Ok(None),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(Some((files, output)))
}

/// Merge the partial vocabularies into the vocabulary of `dir` with `threads` tasks.
/// Returns the number of terms and the maps of the batches to global ids.
#[allow(clippy::too_many_arguments)]
pub(super) fn merge(
    dir: &Path,
    tmp: &Path,
    parts: &[Partial],
    threads: usize,
    plan: BuildPlan,
    codec: VocabCodec,
    full_build: Option<&mut Full>,
    tmp_bytes: &TmpBytes,
    disk: &super::ParseDisk,
    interrupted: &(dyn Fn() -> Result<()> + Sync),
    progress: &(dyn Fn(f64) + Sync),
) -> Result<(u64, Maps)> {
    // Every range has a cursor for each nonempty part. Include reader and map,
    // two growable block buffers, key and tournament scratch, plus worker scratch.
    let inputs = parts.iter().filter(|p| p.keys != 0).count();
    let cursor_pool = plan.share(1280);
    let cursor_bytes = parts
        .iter()
        .filter(|p| p.keys != 0)
        .try_fold(8 * MIB, |n, p| {
            n.checked_add(160 * 1024)?
                .checked_add(p.max_key.checked_mul(8)?)
        })
        .ok_or_else(|| memory::exceeded(cursor_pool, usize::MAX))?;
    // A part contributes at most one short record per range, plus
    // full MAP_BUF records. Both pending and final directories can coexist.
    let full = parts
        .iter()
        .try_fold(0usize, |n, p| {
            n.checked_add(usize::try_from(p.keys / MAP_BUF as u64).ok()?)
        })
        .ok_or_else(|| memory::exceeded(plan.share(256), usize::MAX))?;
    let record_limit = plan.share(256) / 128;
    let max_ranges = record_limit.saturating_sub(full) / parts.len().max(1);
    let dir = if full_build.is_some() { tmp } else { dir };
    let writer = match codec {
        VocabCodec::Front => VocabWriter::create(dir)?,
        VocabCodec::Fsst => {
            let [a, b] = training_sample(parts, interrupted)?;
            let a: Vec<&[u8]> = a.iter().map(|k| &k[..]).collect();
            let b: Vec<&[u8]> = b.iter().map(|k| &k[..]).collect();
            VocabWriter::create_fsst(dir, fsst::Encoder::train([&a, &b]))?
        }
    };
    let upper = parts.iter().fold(0u64, |n, p| n.saturating_add(p.keys));
    let mut w = Vocabulary::new(
        full_build,
        writer,
        interrupted,
        crate::format6::writer::targets(upper, 0).0,
    );
    // If the resource limits already require multiple passes, only the
    // diagnostic event needs to know whether restart samples are complete.
    let sampled = std::cell::LazyCell::new(|| {
        parts
            .iter()
            .all(|p| p.keys.div_ceil(SAMPLE_EVERY) == p.samples.len() as u64)
    });
    let threads = threads.min(cursor_pool / cursor_bytes);
    let map_path = tmp.join("vocab-map");
    let files = if inputs <= MAX_RANGE_INPUTS
        && cursor_bytes <= cursor_pool
        && max_ranges > 0
        && *sampled
    {
        range_files(parts, inputs, threads, &map_path, interrupted)?
    } else {
        None
    };
    let Some((files, output)) = files else {
        crate::disk::ensure_open_files(FILE_HEADROOM + inputs.min(MAX_INPUTS) as u64)?;
        tracing::debug!(target: "sparkles::builder", inputs = parts.len(), sampled = *sampled,
            cursor_bytes, cursor_pool, max_ranges, "bulk multipass merge");
        return multipass::merge(tmp, parts, plan, w, tmp_bytes, disk, interrupted);
    };
    // the range boundaries: quantiles of the sampled keys
    let mut all: Vec<&[u8]> = parts
        .iter()
        .flat_map(|p| p.samples.iter().map(|s| &*s.key))
        .collect();
    all.sort_unstable();
    all.dedup();
    let bytes = parts
        .iter()
        .try_fold(0u64, |n, p| n.checked_add(p.bytes))
        .ok_or_else(|| Error::invalid("partial vocabulary size overflow"))?;
    let ranges = (threads.max(1) * 4)
        .max(bytes.div_ceil(RANGE_BYTES) as usize)
        .min(MAX_RANGES.min(max_ranges))
        .min(all.len() + 1);
    let mut bounds: Vec<&[u8]> = (1..ranges).map(|i| all[i * all.len() / ranges]).collect();
    bounds.dedup();
    let ranges = bounds.len() + 1;
    tracing::debug!(target: "sparkles::builder", inputs = parts.len(), ranges,
        workers = threads.max(1).min(ranges), cursor_bytes, cursor_pool, "bulk range merge");
    let held = memory::pool(plan.share(RANGE_MEMORY));
    let map_file = MapFile {
        output: Mutex::new((BufWriter::with_capacity(MIB, output), 0)),
        disk: disk.clone(),
    };
    let mut records: Vec<Vec<MapRecord>> = (0..parts.len()).map(|_| Vec::new()).collect();
    let mut starts = Vec::with_capacity(ranges + 1);
    let mut key = Vec::new();
    let written = ordered_ranges(
        ranges,
        threads.max(1).min(ranges),
        |cursors: &mut Vec<Cursor>, r, restart| {
            interrupted()?;
            if restart {
                cursors.clear();
                let lo = r.checked_sub(1).map(|i| bounds[i]);
                for file in &files {
                    interrupted()?;
                    if let Some(c) = seek(parts, file, lo, interrupted)? {
                        cursors.push(c);
                    }
                }
            }
            let hi = bounds.get(r).copied();
            merge_range(tmp, cursors, r, hi, &held, &map_file, interrupted)
        },
        |range, out| {
            progress(range as f64 / ranges as f64);
            starts.push(w.len());
            key.clear();
            match out.keys {
                RangeKeys::Memory(bytes, reserved) => {
                    let mut pos = 0usize;
                    for i in 0..out.terms {
                        if i.is_multiple_of(BLOCK_KEYS) {
                            interrupted()?;
                        }
                        read_front_coded_slice(&bytes, &mut pos, &mut key)?;
                        w.push(&key)?;
                    }
                    drop(bytes);
                    drop(reserved);
                }
                RangeKeys::File(path, bytes) => {
                    let mut f = BufReader::with_capacity(1 << 20, File::open(&path)?);
                    tmp_bytes.add(Tmp::VocabRanges, bytes);
                    for i in 0..out.terms {
                        if i.is_multiple_of(BLOCK_KEYS) {
                            interrupted()?;
                        }
                        read_front_coded(&mut f, &mut key)?;
                        w.push(&key)?;
                    }
                    drop(f);
                    std::fs::remove_file(&path)?;
                    disk.release(bytes);
                }
            }
            for (part, rec) in out.records {
                debug_assert_eq!(rec.range, range);
                records[part].push(rec);
            }
            Ok(())
        },
    );
    drop(files);
    starts.push(w.len());
    let (mut mw, map_len) = map_file.output.into_inner();
    let flushed = mw.flush();
    drop(mw);
    let maps = File::open(&map_path).map(|file| Maps {
        path: map_path.clone(),
        file: Positioned::new(file),
        disk: disk.clone(),
        bytes: map_len,
        directory: Directory::Ranges(records),
        starts,
        read_pool: memory::pool(plan.share(192)),
        #[cfg(test)]
        reads: AtomicUsize::new(0),
    });
    if let Err(e) = written.and(flushed.map_err(Error::from)) {
        let _ = std::fs::remove_file(&map_path);
        return Err(e);
    }
    tmp_bytes.add(Tmp::Maps, map_len);
    Ok((w.finish()?, maps?))
}

/// Blocks of partial vocabularies read for the training sample of each kind of key at
/// most.
const TRAIN_BLOCKS: usize = 64;

/// Suffixes of keys of each kind ([`fsst::is_first_kind`] or not) to train the FSST
/// tables on: the keys of up to [`TRAIN_BLOCKS`] blocks of the partial vocabularies, at
/// samples spread evenly over the samples of that kind, each against the key before it
/// in its block. That key is the one before it in its batch rather than in the merged
/// vocabulary, which shares a shorter prefix, but a table trained on these suffixes
/// codes the merged suffixes as well as one trained on those (measured on the DBpedia
/// and 10.5M vocabularies). Each kind takes up to [`fsst::TRAIN_BYTES`].
fn training_sample(parts: &[Partial], check: &dyn Fn() -> Result<()>) -> Result<[Vec<Vec<u8>>; 2]> {
    let mut out: [Vec<Vec<u8>>; 2] = [Vec::new(), Vec::new()];
    for (kind, out) in out.iter_mut().enumerate() {
        let at: Vec<(usize, u64)> = parts
            .iter()
            .enumerate()
            .flat_map(|(i, p)| {
                p.samples
                    .iter()
                    .filter(|s| s.train && usize::from(!fsst::is_first_kind(&s.key)) == kind)
                    .map(move |s| (i, s.offset))
            })
            .collect();
        let step = at.len().div_ceil(TRAIN_BLOCKS).max(1);
        let (mut bytes, mut block, mut comp) = (0, Vec::new(), Vec::new());
        for &(part, offset) in at.iter().step_by(step) {
            check()?;
            if bytes >= fsst::TRAIN_BYTES {
                break;
            }
            let f = Positioned::new(File::open(&parts[part].voc)?);
            let mut len = [0u8; 8];
            f.read_exact_at(&mut len, offset)?;
            let c = u32::from_le_bytes(len[..4].try_into().unwrap()) as usize;
            let raw = u32::from_le_bytes(len[4..].try_into().unwrap()) as usize;
            check_block_lengths(raw, c, parts[part].max_key)?;
            comp.resize(c, 0);
            f.read_exact_at(&mut comp, offset + 8)?;
            codec::decompress(&comp, raw, &mut block, "partial vocabulary")?;
            let bad = || Error::Corrupt("partial vocabulary".into());
            let (mut pos, mut key) = (0, Vec::new());
            while pos < block.len() {
                let shared = read_varint_checked(&block, &mut pos).ok_or_else(bad)? as usize;
                let n = read_varint_checked(&block, &mut pos).ok_or_else(bad)? as usize;
                let end = pos.checked_add(n).ok_or_else(bad)?;
                let rest = block.get(pos..end).ok_or_else(bad)?;
                if shared > key.len()
                    || shared
                        .checked_add(n)
                        .is_none_or(|len| len > parts[part].max_key)
                {
                    return Err(bad());
                }
                pos = end;
                let first = key.is_empty();
                key.truncate(shared);
                key.extend_from_slice(rest);
                if !first && usize::from(!fsst::is_first_kind(&key)) == kind {
                    bytes += rest.len();
                    out.push(rest.to_vec());
                }
            }
        }
    }
    Ok(out)
}

/// Range workers keep independent offsets, including on platforms where
/// positional I/O mutates the file cursor. Sequential passes own their file.
enum Input {
    Sequential(File),
    Range {
        file: Arc<Positioned>,
        offset: u64,
        end: u64,
    },
}

impl Read for Input {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            Self::Sequential(f) => f.read(buf),
            Self::Range { file, offset, end } => {
                let n = end.saturating_sub(*offset).min(buf.len() as u64) as usize;
                file.read_exact_at(&mut buf[..n], *offset)?;
                *offset += n as u64;
                Ok(n)
            }
        }
    }
}

/// The read position of one partial vocabulary within a range.
struct Cursor {
    r: BufReader<Input>,
    /// the current block, decoded, and the read position in it
    block: Vec<u8>,
    pos: usize,
    comp: Vec<u8>,
    /// The next key to emit. A range boundary leaves it in place.
    key: Vec<u8>,
    exhausted: bool,
    #[cfg(test)]
    decoded: u64,
    /// rank of the next key
    rank: u64,
    keys: u64,
    max_key: usize,
    /// the batch, and its ids not written yet
    part: usize,
    tagged: bool,
    map: Vec<u64>,
}

fn check_block_lengths(raw: usize, comp: usize, max_key: usize) -> Result<()> {
    if raw > BLOCK_BYTES + max_key + 20 || comp > codec::max_compressed_size(raw) {
        return Err(Error::Corrupt("partial vocabulary block length".into()));
    }
    Ok(())
}

impl Cursor {
    /// Read the next key into `self.key`. False at the end of the partial vocabulary.
    fn advance(&mut self) -> Result<bool> {
        if self.rank == self.keys {
            return Ok(false);
        }
        let bad = || Error::Corrupt("partial vocabulary".into());
        if self.pos == self.block.len() {
            let mut len = [0u8; 8];
            self.r.read_exact(&mut len)?;
            let comp = u32::from_le_bytes(len[..4].try_into().unwrap()) as usize;
            let raw = u32::from_le_bytes(len[4..].try_into().unwrap()) as usize;
            check_block_lengths(raw, comp, self.max_key)?;
            self.comp.resize(comp, 0);
            self.r.read_exact(&mut self.comp)?;
            codec::decompress(&self.comp, raw, &mut self.block, "partial vocabulary")?;
            self.pos = 0;
            self.key.clear();
        }
        let shared = read_varint_checked(&self.block, &mut self.pos).ok_or_else(bad)? as usize;
        let len = read_varint_checked(&self.block, &mut self.pos).ok_or_else(bad)? as usize;
        let rest = self
            .block
            .get(self.pos..self.pos.saturating_add(len))
            .ok_or_else(bad)?;
        if shared > self.key.len() || shared.checked_add(len).is_none_or(|n| n > self.max_key) {
            return Err(bad());
        }
        self.key.truncate(shared);
        self.key.extend_from_slice(rest);
        self.pos += len;
        if self.tagged {
            self.part =
                usize::try_from(read_varint_checked(&self.block, &mut self.pos).ok_or_else(bad)?)
                    .map_err(|_| bad())?;
        }
        self.rank += 1;
        #[cfg(test)]
        {
            self.decoded += 1;
        }
        Ok(true)
    }

    fn put(&mut self, out: &mut MapOut, id: u64) -> Result<()> {
        self.map.push(id);
        if self.map.len() == MAP_BUF {
            self.flush(out)?;
        }
        Ok(())
    }

    fn flush(&mut self, out: &mut MapOut) -> Result<()> {
        if self.map.is_empty() {
            return Ok(());
        }
        let at = out.buf.len();
        let mut prev = 0;
        for (i, &v) in self.map.iter().enumerate() {
            write_varint(&mut out.buf, if i == 0 { v } else { v - prev });
            prev = v;
        }
        out.pending.push((
            self.part,
            MapRecord {
                range: out.range,
                offset: at as u64,
                len: (out.buf.len() - at) as u32,
                count: self.map.len() as u32,
            },
        ));
        self.map.clear();
        if out.buf.len() >= MAP_FLUSH {
            out.append()?;
        }
        Ok(())
    }
}

/// The map records of a range, collected and appended to the map file in groups.
struct MapOut<'a> {
    range: usize,
    file: &'a MapFile,
    /// records not appended yet, with offsets into `buf`
    buf: Vec<u8>,
    pending: Vec<(usize, MapRecord)>,
    /// records appended, with offsets into the file
    records: Vec<(usize, MapRecord)>,
}

impl MapOut<'_> {
    fn append(&mut self) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let base = {
            self.file.disk.admit(self.buf.len() as u64)?;
            let mut f = self.file.output.lock();
            let base = f.1;
            let end = base
                .checked_add(self.buf.len() as u64)
                .ok_or_else(|| Error::invalid("vocabulary map length overflow"))?;
            f.0.write_all(&self.buf)?;
            f.1 = end;
            base
        };
        self.records
            .extend(self.pending.drain(..).map(|(part, mut rec)| {
                rec.offset += base;
                (part, rec)
            }));
        self.buf.clear();
        Ok(())
    }
}

/// Where a range writes its distinct keys: memory while [`RANGE_MEMORY`] allows it, and
/// a file after that.
struct KeysOut {
    mem: Vec<u8>,
    /// bytes of [`RANGE_MEMORY`] this range holds
    reserved: MemoryLease,
    file: Option<File>,
    written: u64,
    disk: super::ParseDisk,
    path: PathBuf,
}

impl KeysOut {
    fn write(&mut self, bytes: &[u8]) -> Result<()> {
        if self.file.is_some() {
            // Keep one output buffer in the worker scratch allowance. Charge
            // a whole write at once, never take the ledger lock per key.
            if bytes.len() > self.mem.capacity() - self.mem.len() {
                return self.spill(bytes);
            }
            self.mem.extend_from_slice(bytes);
            return Ok(());
        }
        let need = self
            .mem
            .len()
            .checked_add(bytes.len())
            .ok_or_else(|| Error::invalid("vocabulary range size overflow"))?
            as u64;
        if need > self.reserved.bytes() {
            let old = self.reserved.bytes();
            let Some(next) = old
                .checked_mul(2)
                .and_then(|n| need.max(n).checked_next_multiple_of(RANGE_STEP))
            else {
                return self.spill(bytes);
            };
            // Admit the replacement before releasing the old capacity.
            if self.reserved.try_grow(next).is_err() {
                return self.spill(bytes);
            }
            self.mem.reserve_exact(next as usize - self.mem.len());
            self.reserved.shrink(old).map_err(memory::refused)?;
        }
        self.mem.extend_from_slice(bytes);
        Ok(())
    }

    /// Move the keys to a file, and write `bytes` after them.
    fn spill(&mut self, bytes: &[u8]) -> Result<()> {
        let first = self.file.is_none();
        if first {
            self.file = Some(File::create(&self.path)?);
        }
        let f = self.file.as_mut().unwrap();
        let len = self.mem.len() as u64 + bytes.len() as u64;
        self.disk.admit(len)?;
        self.written += len;
        f.write_all(&self.mem)?;
        f.write_all(bytes)?;
        if first {
            self.mem = Vec::with_capacity(MIB);
            self.reserved
                .shrink(self.reserved.bytes())
                .map_err(memory::refused)?;
        } else {
            self.mem.clear();
        }
        Ok(())
    }

    fn finish(self) -> Result<RangeKeys> {
        match self.file {
            Some(mut f) => {
                self.disk.admit(self.mem.len() as u64)?;
                f.write_all(&self.mem)?;
                Ok(RangeKeys::File(
                    self.path,
                    self.written + self.mem.len() as u64,
                ))
            }
            None => Ok(RangeKeys::Memory(self.mem, self.reserved)),
        }
    }
}

/// Open partial vocabulary `part` at the first key not below `lo`.
fn seek(
    parts: &[Partial],
    file: &RangeFile,
    lo: Option<&[u8]>,
    check: &dyn Fn() -> Result<()>,
) -> Result<Option<Cursor>> {
    let part = file.part;
    let p = &parts[part];
    let (mut rank, mut offset) = (0, 0);
    if let Some(lo) = lo {
        // the last sample at or below `lo`
        let i = p.samples.partition_point(|s| *s.key <= *lo);
        if i > 0 {
            (rank, offset) = (p.samples[i - 1].rank, p.samples[i - 1].offset);
        }
    }
    let input = Input::Range {
        file: file.file.clone(),
        offset,
        end: p.bytes,
    };
    open_cursor(input, part, p.keys, p.max_key, Some((rank, lo)), check)
}

// A tagged run is always read sequentially, starting just after its header.
fn open_cursor(
    f: Input,
    part: usize,
    keys: u64,
    max_key: usize,
    restart: Option<(u64, Option<&[u8]>)>,
    check: &dyn Fn() -> Result<()>,
) -> Result<Option<Cursor>> {
    let r = BufReader::with_capacity(16 << 10, f);
    let (rank, lo) = restart.unwrap_or_default();
    let mut c = Cursor {
        r,
        block: Vec::new(),
        pos: 0,
        comp: Vec::new(),
        key: Vec::new(),
        exhausted: false,
        #[cfg(test)]
        decoded: 0,
        rank,
        keys,
        max_key,
        tagged: restart.is_none(),
        part,
        map: Vec::new(),
    };
    while c.advance()? {
        if c.rank.is_multiple_of(BLOCK_KEYS) {
            check()?;
        }
        if lo.is_none_or(|lo| *c.key >= *lo) {
            return Ok(Some(c));
        }
    }
    Ok(None)
}

/// Merge the keys in `[lo, hi)` of every partial vocabulary, keep the distinct ones
/// front-coded, and append the ids of the batches' keys in the range to the map file.
fn merge_range(
    tmp: &Path,
    cursors: &mut [Cursor],
    r: usize,
    hi: Option<&[u8]>,
    held: &ParentHandle,
    map_file: &MapFile,
    check: &dyn Fn() -> Result<()>,
) -> Result<RangeOut> {
    let mut out = KeysOut {
        mem: Vec::new(),
        reserved: held.reserve(0).map_err(memory::refused)?,
        file: None,
        written: 0,
        disk: map_file.disk.clone(),
        path: tmp.join(format!("vocab-range-{r}")),
    };
    let mut maps = MapOut {
        range: r,
        file: map_file,
        buf: Vec::new(),
        pending: Vec::new(),
        records: Vec::new(),
    };
    let mut n = 0u64;
    let mut last: Vec<u8> = Vec::new();
    let mut buf = Vec::new();
    tournament(cursors, hi, check, |c| {
        if n == 0 || c.key != last {
            front_code(&last, &c.key, n == 0, &mut buf);
            out.write(&buf)?;
            last.clone_from(&c.key);
            n += 1;
        }
        c.put(&mut maps, n - 1)
    })?;
    for c in cursors {
        if !c.map.is_empty() {
            check()?;
        }
        c.flush(&mut maps)?;
    }
    maps.append()?;
    Ok(RangeOut {
        terms: n,
        keys: out.finish()?,
        records: maps.records,
    })
}

fn tournament(
    cursors: &mut [Cursor],
    hi: Option<&[u8]>,
    check: &dyn Fn() -> Result<()>,
    mut visit: impl FnMut(&mut Cursor) -> Result<()>,
) -> Result<()> {
    // Replay only the winner's path. Each internal node keeps the loser
    // of its last match, so advancing a cursor never copies its head key.
    let leaves = cursors.len().next_power_of_two();
    let empty = cursors.len();
    let mut losers = vec![empty; leaves];
    let play = |a: usize, b: usize, inputs: &[Cursor]| {
        if b == empty || (a != empty && (&inputs[a].key, a) <= (&inputs[b].key, b)) {
            (a, b)
        } else {
            (b, a)
        }
    };
    let mut winner = empty;
    for i in 0..leaves {
        if i.is_multiple_of(256) {
            check()?;
        }
        winner = match cursors.get(i) {
            Some(c) if !c.exhausted && hi.is_none_or(|h| *c.key < *h) => i,
            _ => empty,
        };
        // While building left to right, a left child parks its winner
        // in the parent's slot until its right sibling is complete.
        let mut node = leaves + i;
        while node > 1 {
            let parent = node / 2;
            if node.is_multiple_of(2) {
                losers[parent] = winner;
                break;
            }
            (winner, losers[parent]) = play(winner, losers[parent], cursors);
            node = parent;
        }
    }
    let mut visits = 0u64;
    while winner != empty {
        let i = winner;
        if visits.is_multiple_of(BLOCK_KEYS) {
            check()?;
        }
        visits += 1;
        let c = &mut cursors[i];
        visit(c)?;
        if !c.advance()? {
            c.exhausted = true;
        }
        if c.exhausted || hi.is_some_and(|h| *c.key >= *h) {
            winner = empty;
        }
        let mut parent = (leaves + i) / 2;
        while parent != 0 {
            (winner, losers[parent]) = play(winner, losers[parent], cursors);
            parent /= 2;
        }
    }
    Ok(())
}

/// `key` front-coded after `prev` into `buf`.
fn front_code(prev: &[u8], key: &[u8], first: bool, buf: &mut Vec<u8>) {
    let shared = if first {
        0
    } else {
        prev.iter().zip(key).take_while(|(a, b)| a == b).count()
    };
    buf.clear();
    write_varint(buf, shared as u64);
    write_varint(buf, (key.len() - shared) as u64);
    buf.extend_from_slice(&key[shared..]);
}

/// Read the next front-coded key directly from an in-memory slice without per-byte `Read`.
#[inline]
fn read_front_coded_slice(bytes: &[u8], pos: &mut usize, key: &mut Vec<u8>) -> Result<()> {
    let bad = || Error::Corrupt("vocabulary range".into());
    let shared = read_varint_checked(bytes, pos).ok_or_else(bad)? as usize;
    let len = read_varint_checked(bytes, pos).ok_or_else(bad)? as usize;
    let end = pos.checked_add(len).ok_or_else(bad)?;
    let rest = bytes.get(*pos..end).ok_or_else(bad)?;
    if shared > key.len() {
        return Err(bad());
    }
    key.truncate(shared);
    key.extend_from_slice(rest);
    *pos = end;
    Ok(())
}

/// Read the next front-coded key into `key`, which holds the previous one.
fn read_front_coded(r: &mut impl Read, key: &mut Vec<u8>) -> Result<()> {
    let mut varint = || -> Result<u64> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let mut b = [0u8];
            r.read_exact(&mut b)?;
            if shift > 63 {
                return Err(Error::Corrupt("vocabulary range".into()));
            }
            v |= ((b[0] & 0x7F) as u64) << shift;
            if b[0] < 0x80 {
                return Ok(v);
            }
            shift += 7;
        }
    };
    let shared = varint()? as usize;
    let len = varint()? as usize;
    if shared > key.len() {
        return Err(Error::Corrupt("vocabulary range".into()));
    }
    key.truncate(shared);
    let at = key.len();
    key.resize(at + len, 0);
    r.read_exact(&mut key[at..])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vocab::Vocab;

    fn key_sets() -> Vec<Vec<Vec<u8>>> {
        // overlapping sorted key sets with several samples each, an empty one, and one
        // with keys long enough to end blocks by their size
        [
            (0u64, 30_000u64, 3u64, 0usize),
            (5, 20_000, 7, 0),
            (0, 0, 1, 0),
            (1, 9000, 2, 0),
            (2, 3000, 11, 900),
        ]
        .iter()
        .map(|&(start, n, step, pad)| {
            let mut v: Vec<Vec<u8>> = (0..n)
                .map(|i| {
                    let mut k = format!("<http://e/{:07}", start + i * step).into_bytes();
                    k.extend(std::iter::repeat_n(b'x', pad * (i as usize % 3)));
                    k
                })
                .collect();
            v.sort();
            v.dedup();
            v
        })
        .collect()
    }

    #[test]
    fn workers_claim_short_runs_with_bounded_reordering() {
        const WORKERS: usize = 3;
        const RANGES: usize = 127;
        let first_claims = std::sync::Barrier::new(WORKERS);
        let waiting = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let mut appended = Vec::new();
        ordered_ranges(
            RANGES,
            WORKERS,
            |next: &mut Option<usize>, r, restart| {
                assert_eq!(restart, *next != Some(r));
                if !r.is_multiple_of(2) {
                    assert!(!restart, "lost the cursor inside a run");
                }
                *next = Some(r + 1);
                let buffered = waiting.fetch_add(1, Ordering::Relaxed) + 1;
                peak.fetch_max(buffered, Ordering::Relaxed);
                // Force concurrent claims before the first append.
                if r < 2 * WORKERS && r.is_multiple_of(2) {
                    first_claims.wait();
                }
                Ok(r)
            },
            |range, value| {
                waiting.fetch_sub(1, Ordering::Relaxed);
                assert_eq!(range, value);
                appended.push(value);
                Ok(())
            },
        )
        .unwrap();
        assert!(appended.into_iter().eq(0..RANGES));
        assert!((WORKERS..=2 * (WORKERS + 1)).contains(&peak.load(Ordering::Relaxed)));
    }

    #[test]
    fn early_range_and_writer_failures_stop_waiting_workers() {
        for fail_merge in [false, true] {
            let result = ordered_ranges(
                101,
                3,
                |_: &mut (), r, _| {
                    if fail_merge && r == 2 {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                },
                |r, ()| {
                    if !fail_merge && r == 2 {
                        Err(Error::Cancelled)
                    } else {
                        Ok(())
                    }
                },
            );
            assert!(matches!(result, Err(Error::Cancelled)));
        }
    }

    #[test]
    fn ranges_merge_like_one_merge() {
        ranges_merge_like_one_merge_with(VocabCodec::Front);
        ranges_merge_like_one_merge_with(VocabCodec::Fsst);
    }

    #[test]
    fn extra_restarts_preserve_fsst_training_and_encoded_vocabulary() {
        let mut iris: Vec<_> = (0..SAMPLE_EVERY + 256)
            .map(|i| format!("<urn:{i:05}"))
            .collect();
        // The second restart exceeds the training allowance. A short
        // sample in the next partial still fits after its descriptor.
        iris[SAMPLE_EVERY as usize].push_str(&"x".repeat(1024));
        let literals: Vec<_> = (0..256).map(|i| format!("\"value-{i:03}")).collect();
        let build = |budget| {
            let dir = tempfile::tempdir().unwrap();
            let tmp = tempfile::tempdir().unwrap();
            let prior = (2 << 20) - 2 * 512 - 300;
            let metadata = Mutex::new(Metadata::new(
                memory::pool(128 * MIB).reserve(prior).unwrap(),
            ));
            let parts: Vec<_> = [&iris, &literals]
                .into_iter()
                .enumerate()
                .map(|(i, keys)| {
                    let voc = tmp.path().join(format!("b{i}.voc"));
                    let (samples, bytes, max_key) = write_partial(
                        &voc,
                        keys.iter().map(String::as_bytes),
                        &metadata,
                        budget,
                        &Default::default(),
                    )
                    .unwrap();
                    Partial {
                        voc,
                        keys: keys.len() as u64,
                        bytes,
                        max_key,
                        samples,
                    }
                })
                .collect();
            assert_eq!(
                parts[0].samples.len(),
                if budget == 2 << 20 { 1 } else { 2 }
            );
            assert!(parts[0].samples[0].train);
            assert!(parts[1].samples[0].train);
            let training = training_sample(&parts, &|| Ok(())).unwrap();
            let (_, maps) = merge(
                dir.path(),
                tmp.path(),
                &parts,
                2,
                BuildPlan::for_bytes(&mut Default::default(), 512 * MIB).unwrap(),
                VocabCodec::Fsst,
                None,
                &Default::default(),
                &Default::default(),
                &|| Ok(()),
                &|_| {},
            )
            .unwrap();
            assert_eq!(
                matches!(maps.directory, Directory::Ranges(_)),
                budget > 2 << 20
            );
            (dir, training)
        };
        let (original, before) = build(2 << 20);
        let (expanded, after) = build(64 << 20);
        assert_eq!(before, after);
        for name in ["vocab.fsst", "vocab.dat", "vocab.off", "vocab.idx"] {
            let read = |dir: &tempfile::TempDir| std::fs::read(dir.path().join(name)).unwrap();
            assert!(read(&original) == read(&expanded), "{name} changed");
        }
    }

    #[test]
    #[cfg(target_pointer_width = "64")]
    fn document_tails_share_descriptors_across_ranges_under_a_14_gib_cap() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let plan = BuildPlan::for_capacity(
            &mut super::super::BuildOptions::default().with_threads(11),
            Some(14 << 30),
        )
        .unwrap();
        // Model 108 document batches and the hot vocabulary. Start above
        // the old 2 MiB sample limit so that every restart exercises the grant.
        let metadata = Mutex::new(Metadata::new(
            memory::pool(plan.share(128)).reserve(2 << 20).unwrap(),
        ));
        let mut parts = Vec::new();
        for i in 0..109 {
            let voc = tmp.path().join(format!("b{i}.voc"));
            let key = format!("<urn:{i:03}");
            let (samples, bytes, max_key) = write_partial(
                &voc,
                [key.as_bytes(), b"<urn:shared"].into_iter(),
                &metadata,
                plan.sample_budget(),
                &Default::default(),
            )
            .unwrap();
            assert_eq!(samples.len(), 1);
            parts.push(Partial {
                voc,
                keys: 2,
                bytes,
                max_key,
                samples,
            });
        }
        let check = || Ok(());
        let (files, output) = range_files(
            &parts,
            parts.len(),
            plan.workers,
            &tmp.path().join("map"),
            &check,
        )
        .unwrap()
        .unwrap();
        assert_eq!(files.len(), 109);
        let mut a = seek(&parts, &files[0], None, &check).unwrap().unwrap();
        let b = seek(&parts, &files[0], Some(b"<urn:shared"), &check)
            .unwrap()
            .unwrap();
        assert_eq!(Arc::strong_count(&files[0].file), 3);
        assert_eq!(a.key, b"<urn:000");
        assert!(a.advance().unwrap());
        assert_eq!(a.key, b.key);
        drop((a, b, files, output));

        let builder = super::super::Builder::new(tmp.path(), Default::default())
            .unwrap()
            .with_volume(
                crate::disk::Reservation::new(tmp.path(), 0, 0)
                    .unwrap()
                    .building(tmp.path()),
            );
        let disk = &builder.parse_disk;
        let (terms, maps) = merge(
            dir.path(),
            tmp.path(),
            &parts,
            plan.workers,
            plan,
            VocabCodec::Front,
            None,
            &Default::default(),
            disk,
            &check,
            &|_| {},
        )
        .unwrap();
        assert_eq!(terms, 110);
        assert!(matches!(maps.directory, Directory::Ranges(_)));
        assert!(maps.starts.len() > plan.workers);
        for i in 0..109 {
            assert_eq!(
                maps.read_with_room(i, 2, 0, &check).unwrap().0,
                [i as u64, 109]
            );
        }
        assert!(maps.bytes > 0);
        assert_eq!(disk.0.as_ref().unwrap().lock().scratch, maps.bytes);
        maps.remove().unwrap();
        assert_eq!(disk.0.as_ref().unwrap().lock().scratch, 0);
    }

    #[test]
    #[cfg(unix)]
    fn occupied_descriptors_leave_room_for_multipass_output() {
        use nix::sys::resource::{Resource, getrlimit, setrlimit};

        // Constrain only the child, never the parallel test harness.
        const CHILD: &str = "SPARKLES_TEST_VOCAB_FD_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    std::thread::current().name().unwrap(),
                    "--nocapture",
                ])
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success(), "descriptor test child failed: {status}");
            return;
        }
        const INPUTS: usize = 96;
        let (_, hard) = getrlimit(Resource::RLIMIT_NOFILE).unwrap();
        let limit = (INPUTS + FILE_HEADROOM as usize) as nix::sys::resource::rlim_t;
        if hard < limit {
            // This host cannot admit the range merge even without other users.
            return;
        }
        setrlimit(Resource::RLIMIT_NOFILE, limit, limit).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let voc = tmp.path().join("shared.voc");
        let metadata = Mutex::new(Metadata::new(memory::pool(MIB).reserve(0).unwrap()));
        let (samples, bytes, max_key) = write_partial(
            &voc,
            [b"duplicate".as_slice()].into_iter(),
            &metadata,
            2 << 20,
            &Default::default(),
        )
        .unwrap();
        let parts: Vec<_> = (0..INPUTS)
            .map(|_| Partial {
                voc: voc.clone(),
                keys: 1,
                bytes,
                max_key,
                samples: samples.clone(),
            })
            .collect();
        let plan = BuildPlan::for_bytes(&mut Default::default(), 512 * MIB).unwrap();
        // Exhaust descriptors on the last input, the map, or a spill.
        // At the sequential fan-in limit only the map and sparse index
        // fit alongside the inputs. A range spill would need another file.
        for (inputs, free) in [
            (INPUTS, INPUTS - 1),
            (INPUTS, INPUTS),
            (INPUTS, INPUTS + 1),
            (MAX_INPUTS, MAX_INPUTS + 2),
        ] {
            let dir = tempfile::tempdir().unwrap();
            // Account for precisely the descriptors the writer will hold.
            let writer = VocabWriter::create(dir.path()).unwrap();
            let mut occupied = Vec::new();
            loop {
                match File::open("/dev/null") {
                    Ok(file) => occupied.push(file),
                    Err(e) if e.raw_os_error() == Some(libc::EMFILE) => break,
                    Err(e) => panic!("filling descriptor table: {e}"),
                }
            }
            occupied.truncate(occupied.len() - free);
            drop(writer);
            let (terms, maps) = merge(
                dir.path(),
                tmp.path(),
                &parts[..inputs],
                2,
                plan,
                VocabCodec::Front,
                None,
                &Default::default(),
                &Default::default(),
                &|| Ok(()),
                &|_| {},
            )
            .unwrap();
            assert_eq!(terms, 1);
            assert!(matches!(maps.directory, Directory::Linked { .. }));
            assert_eq!(
                maps.read_with_room(inputs - 1, 1, 0, &|| Ok(())).unwrap().0,
                [0]
            );
            maps.remove().unwrap();
        }
    }

    #[test]
    fn more_than_thirteen_thousand_inputs_share_a_bounded_merge() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let voc = tmp.path().join("shared.voc");
        let metadata = Mutex::new(Metadata::new(memory::pool(128 * MIB).reserve(0).unwrap()));
        let (_, bytes, max_key) = write_partial(
            &voc,
            [b"duplicate".as_slice()].into_iter(),
            &metadata,
            2 << 20,
            &Default::default(),
        )
        .unwrap();
        // Each input opens its own file description and has a separate
        // destination map, even though the bytes are identical.
        let parts: Vec<_> = (0..13_847)
            .map(|_| Partial {
                voc: voc.clone(),
                keys: 1,
                bytes,
                max_key,
                samples: Vec::new(),
            })
            .collect();
        let (terms, maps) = merge(
            dir.path(),
            tmp.path(),
            &parts,
            12,
            BuildPlan::for_bytes(&mut Default::default(), 512 * MIB).unwrap(),
            VocabCodec::Front,
            None,
            &Default::default(),
            &Default::default(),
            &|| Ok(()),
            &|_| {},
        )
        .unwrap();
        assert_eq!(terms, 1);
        for i in [0, MAX_INPUTS, MAX_INPUTS * MAX_INPUTS, parts.len() - 1] {
            assert_eq!(maps.read_with_room(i, 1, 0, &|| Ok(())).unwrap().0, [0]);
        }
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 2);
    }

    #[test]
    fn linked_maps_match_global_ranks_over_repeated_passes() {
        for codec in [VocabCodec::Front, VocabCodec::Fsst] {
            check_merge(codec, true);
        }
    }

    fn ranges_merge_like_one_merge_with(codec: VocabCodec) {
        check_merge(codec, false);
    }

    fn check_merge(codec: VocabCodec, multipass: bool) {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("tmp");
        std::fs::create_dir_all(&tmp).unwrap();
        let mut sets = key_sets();
        if multipass {
            // Force multiple passes with wide keys, including an empty batch.
            for i in 0..8 {
                sets.push(vec![vec![b'a' + i; 2 * MIB], vec![b'z']]);
            }
        }
        let metadata = Mutex::new(Metadata::new(memory::pool(128 * MIB).reserve(0).unwrap()));
        let parts: Vec<Partial> = sets
            .iter()
            .enumerate()
            .map(|(i, keys)| {
                let voc = tmp.join(format!("b{i}.voc"));
                let (samples, bytes, max_key) = write_partial(
                    &voc,
                    keys.iter().map(|k| &k[..]),
                    &metadata,
                    2 << 20,
                    &Default::default(),
                )
                .unwrap();
                Partial {
                    voc,
                    keys: keys.len() as u64,
                    bytes,
                    max_key,
                    samples,
                }
            })
            .collect();
        let (terms, maps) = merge(
            dir.path(),
            &tmp,
            &parts,
            3,
            BuildPlan::for_bytes(
                &mut Default::default(),
                if multipass { 128 * MIB } else { 2816 * MIB },
            )
            .unwrap(),
            codec,
            None,
            &Default::default(),
            &Default::default(),
            &|| Ok(()),
            &|_| {},
        )
        .unwrap();
        let mut all: Vec<&Vec<u8>> = sets.iter().flatten().collect();
        all.sort();
        all.dedup();
        assert_eq!(terms, all.len() as u64);
        if multipass {
            assert!(matches!(maps.directory, Directory::Linked { .. }));
        } else {
            assert!(maps.starts.len() > 3);
        }
        assert_eq!(maps.starts.last(), Some(&terms));
        let v = Vocab::open(dir.path()).unwrap();
        assert_eq!(v.is_fsst(), codec == VocabCodec::Fsst);
        for (i, keys) in sets.iter().enumerate() {
            let (ids, _lease) = maps
                .read_with_room(i, keys.len() as u64, 0, &|| Ok(()))
                .unwrap();
            assert_eq!(ids.len(), keys.len());
            for (k, &id) in keys.iter().zip(&ids) {
                assert_eq!(&v.get(crate::vocab::VocabRank(id)).unwrap(), k);
            }
        }
        if multipass {
            let file = File::options().write(true).open(&maps.path).unwrap();
            Positioned::new(file).write_all_at(b"VOC-MP99", 0).unwrap();
            assert!(matches!(
                maps.read_with_room(0, sets[0].len() as u64, 0, &|| Ok(())),
                Err(Error::Corrupt(_))
            ));
        }
        // the ranges left no files: the batch files and the map file are left
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), parts.len() + 1);
        maps.remove().unwrap();
        assert_eq!(std::fs::read_dir(&tmp).unwrap().count(), parts.len());
    }

    fn check_map_ids(data: &[u8], second_range: usize, expected: Option<&[u64]>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("map");
        std::fs::write(&path, data).unwrap();
        let record = |range, offset| MapRecord {
            range,
            offset,
            len: 2,
            count: 2,
        };
        let maps = Maps {
            file: Positioned::new(File::open(&path).unwrap()),
            path,
            starts: vec![0, 5, 10],
            disk: Default::default(),
            bytes: 0,
            directory: Directory::Ranges(vec![vec![record(0, 0), record(second_range, 2)]]),
            read_pool: memory::pool(64),
            reads: AtomicUsize::new(0),
        };
        let result = maps.read_with_room(0, 4, 0, &|| Ok(()));
        match expected {
            Some(ids) => assert_eq!(result.unwrap().0, ids),
            None => assert!(
                matches!(result, Err(Error::Corrupt(_))),
                "accepted {data:?}"
            ),
        }
        assert!(maps.read_pool.reserve(64).is_ok());
    }

    #[test]
    fn map_ids_reject_duplicate_delta() {
        check_map_ids(&[0, 0, 2, 1], 0, None);
    }

    #[test]
    fn map_ids_reject_restart_regression() {
        check_map_ids(&[0, 2, 1, 2], 0, None);
        check_map_ids(&[0, 2, 2, 1], 0, None);
    }

    #[test]
    fn map_ids_reject_range_overrun() {
        check_map_ids(&[0, 5, 1, 1], 1, None);
        check_map_ids(&[0, 4, 0, 5], 1, None);
    }

    #[test]
    fn map_ids_allow_zero_first_rank_and_valid_restarts() {
        check_map_ids(&[0, 1, 2, 2], 0, Some(&[0, 1, 2, 4]));
        check_map_ids(&[0, 4, 0, 4], 1, Some(&[0, 4, 5, 9]));
    }

    #[test]
    fn adjacent_ranges_decode_once_and_tiles_obey_their_grant() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path();
        let voc = tmp.join("part");
        let keys: Vec<_> = (0..20 * MAP_BUF).map(|i| format!("<k{i:06}")).collect();
        let metadata = Mutex::new(Metadata::new(memory::pool(MIB).reserve(0).unwrap()));
        let (samples, bytes, max_key) = write_partial(
            &voc,
            keys.iter().map(String::as_bytes),
            &metadata,
            2 << 20,
            &Default::default(),
        )
        .unwrap();
        let parts = [Partial {
            voc,
            keys: keys.len() as u64,
            bytes,
            max_key,
            samples,
        }];
        let check = || Ok(());
        let path = tmp.join("map");
        let (files, output) = range_files(&parts, 1, 1, &path, &check).unwrap().unwrap();
        let mut cursors = [seek(&parts, &files[0], None, &check).unwrap().unwrap()];
        let file = MapFile {
            output: Mutex::new((BufWriter::new(output), 0)),
            disk: Default::default(),
        };
        let held = memory::pool(4 * MIB);
        let mut records = Vec::new();
        let mut starts = Vec::new();
        let mut terms = 0;
        let ends = [4095, 4096, 4097]
            .into_iter()
            .chain((2..=20).map(|i| i * MAP_BUF));
        for (r, end) in ends.enumerate() {
            let hi = keys.get(end).map(String::as_bytes);
            let range = merge_range(tmp, &mut cursors, r, hi, &held, &file, &check).unwrap();
            starts.push(terms);
            terms += range.terms;
            assert_eq!(terms, end as u64);
            records.extend(range.records.into_iter().map(|(_, rec)| rec));
        }
        assert_eq!(cursors[0].decoded, terms);
        assert!(cursors[0].exhausted);
        file.output.into_inner().0.flush().unwrap();
        starts.push(terms);
        let count = records.len();
        let output = keys.len() * 8;
        let peak = output + MAP_TILE;
        let mut maps = Maps {
            file: Positioned::new(File::open(&path).unwrap()),
            path,
            starts,
            disk: Default::default(),
            bytes: 0,
            directory: Directory::Ranges(vec![records]),
            read_pool: memory::pool(peak - 1),
            reads: AtomicUsize::new(0),
        };
        assert!(matches!(
            maps.read_with_room(0, terms, 0, &check),
            Err(Error::BudgetExceeded(_))
        ));
        assert!(maps.read_pool.reserve((peak - 1) as u64).is_ok());
        maps.read_pool = memory::pool(peak);
        maps.reads.store(0, Ordering::Relaxed);
        let (ids, grant) = maps.read_with_room(0, terms, 0, &check).unwrap();
        assert!(ids.iter().copied().eq(0..terms));
        assert_eq!(grant.bytes(), output as u64);
        let reads = maps.reads.load(Ordering::Relaxed);
        assert_eq!(reads, 2);
        assert!(matches!(
            maps.read_with_room(0, u64::MAX, 1, &check),
            Err(Error::Corrupt(_))
        ));
        assert!(matches!(
            maps.read_with_room(0, terms, 0, &|| Err(Error::Cancelled)),
            Err(Error::Cancelled)
        ));
        eprintln!(
            "cursor decoded {} keys for {terms} terms, {count} records in {reads} positioned reads, peak grant {peak} bytes",
            cursors[0].decoded
        );
    }

    #[test]
    fn a_range_past_the_memory_budget_goes_to_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let held = memory::pool(RANGE_STEP as usize);
        let mut out = KeysOut {
            mem: Vec::new(),
            reserved: held.reserve(0).unwrap(),
            file: None,
            written: 0,
            disk: Default::default(),
            path: dir.path().join("r"),
        };
        let mut want = Vec::new();
        for i in 0..100_000u32 {
            let k = format!("key {i:08} ").into_bytes();
            out.write(&k).unwrap();
            want.extend_from_slice(&k);
        }
        // one step fitted the budget, the rest went to the file
        assert!(out.file.is_some());
        assert!(held.reserve(RANGE_STEP).is_ok());
        let RangeKeys::File(p, bytes) = out.finish().unwrap() else {
            panic!("a range past the budget is a file");
        };
        assert_eq!(bytes, want.len() as u64);
        assert_eq!(std::fs::read(p).unwrap(), want);
        // a range in memory gives its memory back when it is dropped
        let mut small = KeysOut {
            mem: Vec::new(),
            reserved: held.reserve(0).unwrap(),
            file: None,
            written: 0,
            disk: Default::default(),
            path: dir.path().join("s"),
        };
        small.write(b"abc").unwrap();
        assert!(held.reserve(1).is_err());
        drop(small);
        assert!(held.reserve(RANGE_STEP).is_ok());
    }
}
