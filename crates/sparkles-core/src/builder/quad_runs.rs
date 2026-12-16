//! Bounded-memory `Gspo`-ordered sorted-run spooler and replayable deduplicating k-way
//! merge for encoded `[Id; 4]` quads.
//!
//! Large graph replacements (such as full-closure reasoning writes) stream quads into a
//! [`SortedQuadSpooler`] instead of collecting all quads into one `Vec<[Id; 4]>` in RAM.
//! Small inputs stay purely in memory with no filesystem overhead; larger inputs sort and
//! deduplicate chunks within `max_run_quads`, spill compressed delta-coded runs to a
//! private temporary directory, and compact levels to bound open files and merge fan-in.
//! Dropping either the spooler or the finished [`SortedQuadRuns`] removes all temporary
//! run files.

use super::codec;
use super::runs::{self, Cursor, PAR_SORT_MIN, RUN_BLOCK, RunWriter};
use crate::error::{Budget, BudgetKind, Error, Result};
use crate::id::{Id, Tag};
use crate::index::{Key, Perm};
use rayon::prelude::*;
use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::collections::binary_heap::PeekMut;
use std::iter::FusedIterator;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Sentinel value indicating `SortedQuadRuns::exact_len` has not yet been determined
/// across multiple spilled runs.
const UNKNOWN_LEN: u64 = u64::MAX;

/// Default maximum encoded quads buffered in memory per run (~64 MiB for `[u64; 4]`).
pub const DEFAULT_MAX_RUN_QUADS: usize = 2_000_000;
/// Default maximum keys per compressed run block (`32,768` keys = 1 MiB decoded).
pub const DEFAULT_MAX_BLOCK_ROWS: usize = RUN_BLOCK;
/// Default maximum runs merged simultaneously in one k-way merge pass.
pub const DEFAULT_MAX_MERGE_FAN_IN: usize = 32;
/// Default per-run buffered I/O size during k-way merge and run compaction.
pub const DEFAULT_MERGE_IO_BUF_BYTES: usize = 64 * 1024;

/// Worst-case heap working-set bytes required for spilling and k-way compacting runs
/// with blocks of up to `max_block_rows` keys, fan-in `max_merge_fan_in`, and
/// `merge_io_buf_bytes` buffered I/O per stream (excluding the spooler's in-memory sort
/// buffer).
///
/// Covers all `max_merge_fan_in` open read cursors (buffered I/O, decoded key block,
/// compressed column buffer, decompressed varint scratch, and k-way merge heap), the
/// shared codec decoder working set, and one [`RunWriter`] (buffered I/O, pending key
/// block, block-encoder scratch, and codec encoder internal working set such as LZ4's
/// 16 KiB hash search table or zstd's compression context). Since single-run spill writes
/// hold only one `BufWriter` plus block-encoder scratch and finalized replay holds at most
/// `max_merge_fan_in` cursors plus the decoder working set, this value strictly bounds all
/// three phases.
pub fn compaction_working_set_bytes(
    max_block_rows: usize,
    max_merge_fan_in: usize,
    merge_io_buf_bytes: usize,
) -> usize {
    let r = max_block_rows.clamp(1, RUN_BLOCK);
    let k = max_merge_fan_in.max(2);
    let io = merge_io_buf_bytes.max(4096);
    let per_cursor = runs::cursor_working_set_bytes(r, io)
        .saturating_add(size_of::<Cursor>())
        .saturating_add(size_of::<Reverse<(Key, usize)>>());
    k.saturating_mul(per_cursor)
        .saturating_add(runs::run_writer_working_set_bytes(r, io))
        .saturating_add(codec::decoder_working_set_bytes())
}

/// Worst-case heap working-set bytes required to replay `run_count` spilled runs with
/// blocks of up to `max_block_rows` keys and `merge_io_buf_bytes` buffered I/O per run,
/// including the active codec decoder's internal working set.
pub fn replay_working_set_bytes(
    max_block_rows: usize,
    run_count: usize,
    merge_io_buf_bytes: usize,
) -> usize {
    if run_count == 0 {
        return 0;
    }
    let r = max_block_rows.clamp(1, RUN_BLOCK);
    let io = merge_io_buf_bytes.max(4096);
    let per_cursor = runs::cursor_working_set_bytes(r, io)
        .saturating_add(size_of::<Cursor>())
        .saturating_add(if run_count > 1 {
            size_of::<Reverse<(Key, usize)>>()
        } else {
            0
        });
    run_count
        .saturating_mul(per_cursor)
        .saturating_add(codec::decoder_working_set_bytes())
}

/// Configuration for [`SortedQuadSpooler`].
#[derive(Clone, Debug)]
pub struct QuadRunOptions {
    /// Maximum encoded quads held in memory before sorting, deduplicating, and spilling a
    /// sorted run to disk. Clamped to at least `1`.
    pub max_run_quads: usize,
    /// Maximum keys encoded per compressed block in spilled and compacted run files,
    /// bounding per-cursor decoded-key buffers and codec scratch. Clamped to
    /// `1..=DEFAULT_MAX_BLOCK_ROWS`.
    pub max_block_rows: usize,
    /// Maximum sorted runs merged in a single k-way merge pass, bounding open file
    /// descriptors and decode buffers. Clamped to at least `2`.
    pub max_merge_fan_in: usize,
    /// Per-run buffered I/O size in bytes during k-way merge and compaction. Clamped to
    /// at least `4096`.
    pub merge_io_buf_bytes: usize,
    /// Optional cap on peak temporary disk bytes used by spilled run files.
    pub max_disk_bytes: Option<u64>,
    /// Optional parent directory for the private temporary run directory. When `None`,
    /// the system temporary directory is used.
    pub temp_dir: Option<PathBuf>,
}

impl Default for QuadRunOptions {
    fn default() -> Self {
        Self {
            max_run_quads: DEFAULT_MAX_RUN_QUADS,
            max_block_rows: DEFAULT_MAX_BLOCK_ROWS,
            max_merge_fan_in: DEFAULT_MAX_MERGE_FAN_IN,
            merge_io_buf_bytes: DEFAULT_MERGE_IO_BUF_BYTES,
            max_disk_bytes: None,
            temp_dir: None,
        }
    }
}

impl QuadRunOptions {
    /// Worst-case heap working-set bytes required across spilling, k-way compaction, and
    /// run replay for these options (excluding the spooler's in-memory sort buffer).
    pub fn codec_working_set_bytes(&self) -> usize {
        compaction_working_set_bytes(
            self.max_block_rows,
            self.max_merge_fan_in,
            self.merge_io_buf_bytes,
        )
    }

    /// Worst-case heap working-set bytes required to replay `run_count` spilled runs
    /// produced with these options.
    pub fn replay_working_set_bytes_for(&self, run_count: usize) -> usize {
        replay_working_set_bytes(self.max_block_rows, run_count, self.merge_io_buf_bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GraphScope {
    Empty,
    Single(Id),
    Multiple,
}

#[derive(Clone, Debug)]
struct RunFile {
    path: PathBuf,
    /// Exact number of deduplicated keys in this run.
    len: u64,
    /// Compressed file size on disk in bytes.
    bytes: u64,
    /// Compaction level (`0` for directly spilled memory buffers, `1+` for merged runs).
    level: u8,
}

#[inline]
fn quad_has_invalid_term(q: &[Id; 4]) -> bool {
    q.iter().any(|id| {
        matches!(id.tag(), Tag::Local | Tag::Undef)
            || id.tag() == Tag::BNode && id.payload() & Id::LOCAL_BNODE_BIT != 0
    })
}

fn sort_and_dedup(keys: &mut Vec<Key>) {
    if keys.len() >= PAR_SORT_MIN {
        keys.par_sort_unstable();
    } else {
        keys.sort_unstable();
    }
    keys.dedup();
}

/// Bounded-memory spooler that accepts streaming `[Id; 4]` quads, sorts and deduplicates
/// them in ascending [`Perm::Gspo`] order, and produces a replayable [`SortedQuadRuns`].
///
/// Small inputs remain in memory and create no temporary files. Larger inputs spill
/// compressed sorted runs to a private temporary directory owned by this spooler and
/// transferred to [`SortedQuadRuns`] on [`finish`](Self::finish). Dropping the spooler
/// before finishing removes all temporary run files.
pub struct SortedQuadSpooler {
    opts: QuadRunOptions,
    max_run_quads: usize,
    max_block_rows: usize,
    max_merge_fan_in: usize,
    merge_io_buf_bytes: usize,
    buf: Vec<Key>,
    runs: Vec<RunFile>,
    dir: Option<tempfile::TempDir>,
    next_run_id: u64,
    pushed: u64,
    disk_bytes: u64,
    peak_disk_bytes: u64,
    graph_scope: GraphScope,
    has_default_graph: bool,
    has_invalid_term: bool,
    poisoned: bool,
}

impl std::fmt::Debug for SortedQuadSpooler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SortedQuadSpooler")
            .field("max_run_quads", &self.max_run_quads)
            .field("max_merge_fan_in", &self.max_merge_fan_in)
            .field("buffered_quads", &self.buf.len())
            .field("spilled_runs", &self.runs.len())
            .field("pushed", &self.pushed)
            .field("disk_bytes", &self.disk_bytes)
            .field("peak_disk_bytes", &self.peak_disk_bytes)
            .field("poisoned", &self.poisoned)
            .finish()
    }
}

impl SortedQuadSpooler {
    /// Create a spooler with the given memory, fan-in, and temporary-disk bounds.
    pub fn new(opts: QuadRunOptions) -> Self {
        let max_run_quads = opts.max_run_quads.max(1);
        let max_block_rows = opts.max_block_rows.clamp(1, RUN_BLOCK);
        let max_merge_fan_in = opts.max_merge_fan_in.max(2);
        let merge_io_buf_bytes = opts.merge_io_buf_bytes.max(4096);
        Self {
            opts,
            max_run_quads,
            max_block_rows,
            max_merge_fan_in,
            merge_io_buf_bytes,
            buf: Vec::new(),
            runs: Vec::new(),
            dir: None,
            next_run_id: 0,
            pushed: 0,
            disk_bytes: 0,
            peak_disk_bytes: 0,
            graph_scope: GraphScope::Empty,
            has_default_graph: false,
            has_invalid_term: false,
            poisoned: false,
        }
    }

    /// Create a spooler with [`QuadRunOptions::default`].
    pub fn with_defaults() -> Self {
        Self::new(QuadRunOptions::default())
    }

    /// The options configured for this spooler.
    pub fn options(&self) -> &QuadRunOptions {
        &self.opts
    }

    /// Number of quads currently buffered in memory awaiting sort/spill.
    pub fn buffered_quads(&self) -> usize {
        self.buf.len()
    }

    /// Number of sorted run files currently on disk.
    pub fn spilled_runs(&self) -> usize {
        self.runs.len()
    }

    /// Total raw quads pushed so far (including duplicates).
    pub fn pushed_quads(&self) -> u64 {
        self.pushed
    }

    /// Current temporary disk bytes occupied by active run files.
    pub fn disk_bytes(&self) -> u64 {
        self.disk_bytes
    }

    /// Peak temporary disk bytes reached so far across spills and compactions.
    pub fn peak_disk_bytes(&self) -> u64 {
        self.peak_disk_bytes
    }

    /// Path of the private temporary run directory, if a spill has occurred.
    pub fn temp_dir_path(&self) -> Option<&Path> {
        self.dir.as_ref().map(tempfile::TempDir::path)
    }

    /// Whether this spooler has been poisoned by a failed write or check and will
    /// reject all further pushes and finalization.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }

    /// Update the maximum in-memory run size threshold (`max_run_quads >= 1`) without
    /// altering already-spilled runs.
    pub fn set_max_run_quads(&mut self, max_run_quads: usize) -> Result<()> {
        self.check_not_poisoned()?;
        let clamped = max_run_quads.max(1);
        self.max_run_quads = clamped;
        self.opts.max_run_quads = clamped;
        Ok(())
    }

    /// Update run-size and spill/merge parameters before the first run has been spilled to
    /// disk. Returns an error if a run has already been spilled and any codec/merge
    /// parameter differs from the active configuration.
    pub fn set_spill_params(
        &mut self,
        max_run_quads: usize,
        max_block_rows: usize,
        max_merge_fan_in: usize,
        merge_io_buf_bytes: usize,
    ) -> Result<()> {
        self.check_not_poisoned()?;
        let max_run_quads = max_run_quads.max(1);
        let max_block_rows = max_block_rows.clamp(1, RUN_BLOCK);
        let max_merge_fan_in = max_merge_fan_in.max(2);
        let merge_io_buf_bytes = merge_io_buf_bytes.max(4096);
        if !self.runs.is_empty()
            && (self.max_block_rows != max_block_rows
                || self.max_merge_fan_in != max_merge_fan_in
                || self.merge_io_buf_bytes != merge_io_buf_bytes)
        {
            return Err(Error::invalid(
                "cannot change sorted quad spooler codec parameters after spilling",
            ));
        }
        self.max_run_quads = max_run_quads;
        self.max_block_rows = max_block_rows;
        self.max_merge_fan_in = max_merge_fan_in;
        self.merge_io_buf_bytes = merge_io_buf_bytes;
        self.opts.max_run_quads = max_run_quads;
        self.opts.max_block_rows = max_block_rows;
        self.opts.max_merge_fan_in = max_merge_fan_in;
        self.opts.merge_io_buf_bytes = merge_io_buf_bytes;
        Ok(())
    }

    /// Sort and deduplicate currently buffered quads in place without spilling to disk,
    /// returning the remaining buffered count.
    pub fn compact_buf_in_place(&mut self) -> Result<usize> {
        self.check_not_poisoned()?;
        sort_and_dedup(&mut self.buf);
        Ok(self.buf.len())
    }

    /// Sort, deduplicate, and flush the current in-memory buffer to a spilled run on disk
    /// (if non-empty), poisoning the spooler on failure.
    pub fn spill_buf_checked(&mut self, check: impl Fn() -> Result<()>) -> Result<()> {
        self.check_not_poisoned()?;
        if self.buf.is_empty() {
            return Ok(());
        }
        sort_and_dedup(&mut self.buf);
        if let Err(e) = self.spill_sorted_buf(&check) {
            self.poisoned = true;
            self.buf.clear();
            return Err(e);
        }
        Ok(())
    }

    fn check_not_poisoned(&self) -> Result<()> {
        if self.poisoned {
            return Err(Error::invalid(
                "sorted quad spooler is poisoned after a failed write or check",
            ));
        }
        Ok(())
    }

    /// Push one encoded `[s, p, o, g]` quad into the spooler.
    #[inline]
    pub fn push(&mut self, quad: [Id; 4]) -> Result<()> {
        self.push_inner(quad, &|| Ok(()))
    }

    /// Push one encoded `[s, p, o, g]` quad into the spooler, forwarding `check` to any
    /// spill or level compaction triggered by this push.
    #[inline]
    pub fn push_checked(&mut self, quad: [Id; 4], check: impl Fn() -> Result<()>) -> Result<()> {
        self.push_inner(quad, &check)
    }

    #[inline]
    fn push_inner(&mut self, quad: [Id; 4], check: &dyn Fn() -> Result<()>) -> Result<()> {
        self.check_not_poisoned()?;
        if self.pushed >= UNKNOWN_LEN - 1 {
            self.poisoned = true;
            return Err(Error::invalid("quad spool row count overflow"));
        }
        match self.graph_scope {
            GraphScope::Empty => self.graph_scope = GraphScope::Single(quad[3]),
            GraphScope::Single(g) if g == quad[3] => {}
            _ => self.graph_scope = GraphScope::Multiple,
        }
        if quad[3] == Id::DEFAULT_GRAPH {
            self.has_default_graph = true;
        }
        if !self.has_invalid_term && quad_has_invalid_term(&quad) {
            self.has_invalid_term = true;
        }
        if self.buf.len() == self.buf.capacity() {
            let next = self
                .buf
                .capacity()
                .saturating_mul(2)
                .max(1024)
                .min(self.max_run_quads);
            if next > self.buf.len() {
                self.buf.reserve_exact(next - self.buf.len());
            }
        }
        self.buf.push(Perm::Gspo.to_key(&quad));
        self.pushed += 1;
        if self.buf.len() >= self.max_run_quads {
            sort_and_dedup(&mut self.buf);
            // Only spill when deduplication did not collapse the buffer below half full
            // (or when `max_run_quads <= 2`), preventing tiny runs on heavy-duplicate input.
            if (self.buf.len() > self.max_run_quads / 2
                || (self.max_run_quads <= 2 && !self.buf.is_empty()))
                && let Err(e) = self.spill_sorted_buf(check)
            {
                self.poisoned = true;
                self.buf.clear();
                return Err(e);
            }
        }
        Ok(())
    }

    /// Push a slice of encoded quads into the spooler.
    pub fn push_slice(&mut self, quads: &[[Id; 4]]) -> Result<()> {
        self.check_not_poisoned()?;
        for &q in quads {
            self.push_inner(q, &|| Ok(()))?;
        }
        Ok(())
    }

    /// Push a slice of encoded quads into the spooler, polling `check` periodically and
    /// during any triggered spill or compaction.
    pub fn push_slice_checked(
        &mut self,
        quads: &[[Id; 4]],
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        self.extend_quads_checked(quads.iter().copied(), check)
    }

    /// Push every quad produced by `iter` into the spooler.
    pub fn extend_quads<I: IntoIterator<Item = [Id; 4]>>(&mut self, iter: I) -> Result<()> {
        self.check_not_poisoned()?;
        for q in iter {
            self.push_inner(q, &|| Ok(()))?;
        }
        Ok(())
    }

    /// Push every quad produced by `iter` into the spooler, polling `check` periodically
    /// and during any triggered spill or compaction.
    pub fn extend_quads_checked<I: IntoIterator<Item = [Id; 4]>>(
        &mut self,
        iter: I,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        self.check_not_poisoned()?;
        let mut since_check = 0usize;
        for q in iter {
            since_check += 1;
            if since_check >= super::INTERRUPT_EVERY as usize {
                since_check = 0;
                // The caller cannot finish a replacement with only the prefix
                // accepted before this check failed.
                check().inspect_err(|_| self.poisoned = true)?;
            }
            self.push_inner(q, &check)?;
        }
        Ok(())
    }

    /// Finalize all buffered quads and return a replayable [`SortedQuadRuns`].
    pub fn finish(self) -> Result<SortedQuadRuns> {
        self.finish_checked(|| Ok(()))
    }

    /// Finalize all buffered quads while periodically invoking `check` for cancellation or
    /// deadline enforcement during any final run compaction.
    pub fn finish_checked(mut self, check: impl Fn() -> Result<()>) -> Result<SortedQuadRuns> {
        self.check_not_poisoned()?;
        check()?;
        if self.runs.is_empty() {
            sort_and_dedup(&mut self.buf);
            let len = self.buf.len() as u64;
            return Ok(SortedQuadRuns {
                storage: Storage::Memory(self.buf),
                exact_len: AtomicU64::new(len),
                min_len: len,
                upper_bound_len: len,
                disk_bytes: 0,
                peak_disk_bytes: 0,
                graph_scope: self.graph_scope,
                has_default_graph: self.has_default_graph,
                has_invalid_term: self.has_invalid_term,
            });
        }
        if !self.buf.is_empty() {
            sort_and_dedup(&mut self.buf);
            self.spill_sorted_buf(&check)?;
        }
        // Release the in-memory sort buffer before any final compaction or merge.
        self.buf = Vec::new();
        let poll = RunPoll::new(&check);
        while self.runs.len() > self.max_merge_fan_in {
            check()?;
            self.runs.sort_unstable_by_key(|r| r.bytes);
            let excess = self.runs.len() - self.max_merge_fan_in;
            let k = (excess + 1).min(self.max_merge_fan_in).max(2);
            let batch: Vec<RunFile> = self.runs.drain(..k).collect();
            let next_level = batch
                .iter()
                .map(|r| r.level)
                .max()
                .unwrap_or(0)
                .saturating_add(1);
            let merged = match self.merge_batch_to_run(&batch, next_level, &poll) {
                Ok(m) => m,
                Err(e) => {
                    self.runs.extend(batch);
                    return Err(e);
                }
            };
            for old in batch {
                if std::fs::remove_file(&old.path).is_ok() {
                    self.disk_bytes = self.disk_bytes.saturating_sub(old.bytes);
                }
            }
            self.runs.push(merged);
        }
        let exact = if self.runs.len() == 1 {
            self.runs[0].len
        } else {
            UNKNOWN_LEN
        };
        let min_len = self.runs.iter().map(|r| r.len).max().unwrap_or(0);
        let upper_bound_len = self
            .runs
            .iter()
            .fold(0u64, |acc, r| acc.saturating_add(r.len));
        let dir = self.dir.expect("spilled runs always own a temp dir");
        Ok(SortedQuadRuns {
            storage: Storage::Disk {
                runs: self.runs,
                io_buf_bytes: self.merge_io_buf_bytes,
                block_rows: self.max_block_rows,
                _dir: dir,
            },
            exact_len: AtomicU64::new(exact),
            min_len,
            upper_bound_len,
            disk_bytes: self.disk_bytes,
            peak_disk_bytes: self.peak_disk_bytes,
            graph_scope: self.graph_scope,
            has_default_graph: self.has_default_graph,
            has_invalid_term: self.has_invalid_term,
        })
    }

    fn ensure_dir(&mut self) -> Result<&Path> {
        if self.dir.is_none() {
            let mut b = tempfile::Builder::new();
            b.prefix("sparkles-bulk-runs-");
            let t = match &self.opts.temp_dir {
                Some(parent) => {
                    std::fs::create_dir_all(parent)?;
                    b.tempdir_in(parent)?
                }
                None => b.tempdir()?,
            };
            self.dir = Some(t);
        }
        Ok(self.dir.as_ref().expect("created above").path())
    }

    fn next_run_path(&mut self) -> Result<PathBuf> {
        let id = self.next_run_id;
        self.next_run_id = id
            .checked_add(1)
            .ok_or_else(|| Error::invalid("spool run count overflow"))?;
        let dir = self.ensure_dir()?;
        Ok(dir.join(format!("run-{id:06}.bin")))
    }

    fn spill_sorted_buf(&mut self, check: &dyn Fn() -> Result<()>) -> Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        check()?;
        if let Some(limit) = self.opts.max_disk_bytes
            && self.disk_bytes >= limit
        {
            return Err(Error::BudgetExceeded(Budget {
                kind: BudgetKind::Spill,
                limit,
                requested: self.disk_bytes.saturating_add(1),
            }));
        }
        let path = self.next_run_path()?;
        let disk_budget = Some((
            self.disk_bytes,
            self.opts.max_disk_bytes.unwrap_or(u64::MAX),
        ));
        let bytes = match runs::write_run_bounded(
            &path,
            &self.buf,
            self.merge_io_buf_bytes,
            self.max_block_rows,
            disk_budget,
        ) {
            Ok(b) => b,
            Err(e) => {
                let _ = std::fs::remove_file(&path);
                return Err(e);
            }
        };
        self.disk_bytes = self
            .disk_bytes
            .checked_add(bytes)
            .ok_or_else(|| Error::invalid("spool byte count overflow"))?;
        self.peak_disk_bytes = self.peak_disk_bytes.max(self.disk_bytes);
        self.runs.push(RunFile {
            path,
            len: self.buf.len() as u64,
            bytes,
            level: 0,
        });
        self.buf.clear();
        self.compact_full_levels(check)
    }

    fn compact_full_levels(&mut self, check: &dyn Fn() -> Result<()>) -> Result<()> {
        // A spill can cascade through several levels before returning to the caller.
        let poll = RunPoll::new(check);
        let mut level = 0u8;
        loop {
            let count = self.runs.iter().filter(|r| r.level == level).count();
            if count < self.max_merge_fan_in {
                break;
            }
            let mut batch = Vec::with_capacity(self.max_merge_fan_in);
            let mut remaining = Vec::with_capacity(self.runs.len());
            for r in self.runs.drain(..) {
                if r.level == level && batch.len() < self.max_merge_fan_in {
                    batch.push(r);
                } else {
                    remaining.push(r);
                }
            }
            self.runs = remaining;
            let merged = match self.merge_batch_to_run(&batch, level.saturating_add(1), &poll) {
                Ok(m) => m,
                Err(e) => {
                    self.runs.extend(batch);
                    return Err(e);
                }
            };
            for old in batch {
                if std::fs::remove_file(&old.path).is_ok() {
                    self.disk_bytes = self.disk_bytes.saturating_sub(old.bytes);
                }
            }
            self.runs.push(merged);
            level = level.saturating_add(1);
        }
        Ok(())
    }

    fn merge_batch_to_run(
        &mut self,
        batch: &[RunFile],
        level: u8,
        poll: &RunPoll<'_>,
    ) -> Result<RunFile> {
        let out_path = self.next_run_path()?;
        let disk_budget = Some((
            self.disk_bytes,
            self.opts.max_disk_bytes.unwrap_or(u64::MAX),
        ));
        let res = (|| -> Result<(u64, u64)> {
            let mut cursors = Vec::with_capacity(batch.len());
            for r in batch {
                cursors.push(Cursor::inline_with_bounds(
                    &r.path,
                    self.merge_io_buf_bytes,
                    self.max_block_rows,
                    Some(r.len),
                )?);
            }
            let mut merge = DedupMerge::new(cursors, Some(poll))?;
            let mut writer = RunWriter::create(
                &out_path,
                self.merge_io_buf_bytes,
                self.max_block_rows,
                disk_budget,
            )?;
            while let Some(k) = merge.next_key(Some(poll))? {
                writer.push(k)?;
            }
            writer.finish()
        })();
        match res {
            Ok((bytes, len)) => {
                self.disk_bytes = self
                    .disk_bytes
                    .checked_add(bytes)
                    .ok_or_else(|| Error::invalid("spool byte count overflow"))?;
                self.peak_disk_bytes = self.peak_disk_bytes.max(self.disk_bytes);
                Ok(RunFile {
                    path: out_path,
                    len,
                    bytes,
                    level,
                })
            }
            Err(e) => {
                let _ = std::fs::remove_file(&out_path);
                Err(e)
            }
        }
    }
}

enum Storage {
    Memory(Vec<Key>),
    Disk {
        runs: Vec<RunFile>,
        io_buf_bytes: usize,
        block_rows: usize,
        // Dropped last so all run metadata is gone before the directory is removed.
        _dir: tempfile::TempDir,
    },
}

/// Replayable, bounded-memory collection of deduplicated `[Id; 4]` quads ordered in
/// ascending [`Perm::Gspo`] key order (`[g, s, p, o]`).
///
/// Created by [`SortedQuadSpooler::finish`]. Calling [`iter`](Self::iter) or
/// [`iter_keys`](Self::iter_keys) any number of times replays the exact same sorted,
/// deduplicated stream. Dropping this value deletes any temporary run directory on disk.
pub struct SortedQuadRuns {
    storage: Storage,
    exact_len: AtomicU64,
    min_len: u64,
    upper_bound_len: u64,
    disk_bytes: u64,
    peak_disk_bytes: u64,
    graph_scope: GraphScope,
    has_default_graph: bool,
    has_invalid_term: bool,
}

impl std::fmt::Debug for SortedQuadRuns {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SortedQuadRuns")
            .field("is_spilled", &self.is_spilled())
            .field("run_count", &self.run_count())
            .field("exact_len", &self.exact_len())
            .field("upper_bound_len", &self.upper_bound_len)
            .field("disk_bytes", &self.disk_bytes)
            .field("peak_disk_bytes", &self.peak_disk_bytes)
            .finish()
    }
}

impl SortedQuadRuns {
    /// Turn an owned, validated single-graph replacement into one sorted run.
    pub(crate) fn from_graph(graph: Id, quads: Vec<[Id; 4]>) -> Self {
        if quads.is_empty() {
            return Self::empty();
        }
        let mut keys = quads.into_iter().map(|q| Perm::Gspo.to_key(&q)).collect();
        sort_and_dedup(&mut keys);
        let len = keys.len() as u64;
        Self {
            storage: Storage::Memory(keys),
            exact_len: AtomicU64::new(len),
            min_len: len,
            upper_bound_len: len,
            graph_scope: GraphScope::Single(graph),
            has_default_graph: graph == Id::DEFAULT_GRAPH,
            ..Self::empty()
        }
    }

    /// Return the vector backing a replacement created by `from_graph`.
    pub(crate) fn into_graph(self) -> Vec<[Id; 4]> {
        let Storage::Memory(keys) = self.storage else {
            unreachable!("vector replacements never spill")
        };
        keys.into_iter().map(|k| Perm::Gspo.to_quad(&k)).collect()
    }

    /// An empty `SortedQuadRuns` with zero allocations and no temporary files.
    pub fn empty() -> Self {
        Self {
            storage: Storage::Memory(Vec::new()),
            exact_len: AtomicU64::new(0),
            min_len: 0,
            upper_bound_len: 0,
            disk_bytes: 0,
            peak_disk_bytes: 0,
            graph_scope: GraphScope::Empty,
            has_default_graph: false,
            has_invalid_term: false,
        }
    }

    /// Whether this run set contains zero quads.
    pub fn is_empty(&self) -> bool {
        self.upper_bound_len == 0
    }

    /// Exact number of distinct quads, when already known (always `Some` for in-memory
    /// runs, single-run spills, or after a full merge-scan pass).
    pub fn exact_len(&self) -> Option<u64> {
        let n = self.exact_len.load(Ordering::Relaxed);
        (n != UNKNOWN_LEN).then_some(n)
    }

    /// Lower bound on the number of distinct quads (the largest individual run's length).
    pub fn min_len(&self) -> u64 {
        self.min_len
    }

    /// Upper bound on the number of distinct quads (sum of run lengths before cross-run
    /// deduplication).
    pub fn upper_bound_len(&self) -> u64 {
        self.upper_bound_len
    }

    /// Whether the quads are stored in spilled run files on disk.
    pub fn is_spilled(&self) -> bool {
        matches!(self.storage, Storage::Disk { .. })
    }

    /// Number of sorted run files on disk (`0` when held in memory).
    pub fn run_count(&self) -> usize {
        match &self.storage {
            Storage::Memory(_) => 0,
            Storage::Disk { runs, .. } => runs.len(),
        }
    }

    /// Maximum keys encoded per compressed block in spilled run files (`0` when held in
    /// memory).
    pub fn max_block_rows(&self) -> usize {
        match &self.storage {
            Storage::Memory(_) => 0,
            Storage::Disk { block_rows, .. } => *block_rows,
        }
    }

    /// Worst-case heap working-set bytes required to retain and replay this run set.
    ///
    /// For in-memory runs this is the retained key buffer capacity; for spilled runs this
    /// covers every open cursor's buffered I/O, decoded key block, compressed column
    /// buffer, decompressed varint scratch, k-way merge heap, and the codec decoder's
    /// internal working set.
    pub fn replay_working_set_bytes(&self) -> usize {
        match &self.storage {
            Storage::Memory(keys) => keys.capacity().saturating_mul(size_of::<Key>()),
            Storage::Disk {
                runs,
                io_buf_bytes,
                block_rows,
                ..
            } => replay_working_set_bytes(*block_rows, runs.len(), *io_buf_bytes),
        }
    }

    /// Temporary disk bytes currently occupied by the finalized run files.
    pub fn disk_bytes(&self) -> u64 {
        self.disk_bytes
    }

    /// Peak temporary disk bytes used while producing these runs.
    pub fn peak_disk_bytes(&self) -> u64 {
        self.peak_disk_bytes
    }

    /// Path of the private temporary run directory, if spilled to disk.
    pub fn temp_dir_path(&self) -> Option<&Path> {
        match &self.storage {
            Storage::Memory(_) => None,
            Storage::Disk { _dir, .. } => Some(_dir.path()),
        }
    }

    /// If all quads belong to a single graph, return that graph id. Returns `None` when
    /// empty or spanning multiple graphs.
    pub fn only_graph(&self) -> Option<Id> {
        match self.graph_scope {
            GraphScope::Single(g) => Some(g),
            GraphScope::Empty | GraphScope::Multiple => None,
        }
    }

    /// Whether all quads (if any) belong to `graph`.
    pub fn all_in_graph(&self, graph: Id) -> bool {
        match self.graph_scope {
            GraphScope::Empty => true,
            GraphScope::Single(g) => g == graph,
            GraphScope::Multiple => false,
        }
    }

    /// Whether any quad in this run set belongs to [`Id::DEFAULT_GRAPH`].
    pub(crate) fn has_default_graph(&self) -> bool {
        self.has_default_graph
    }

    /// Whether any quad pushed into this run set carried a query-local or unbound term id.
    pub(crate) fn has_invalid_term(&self) -> bool {
        self.has_invalid_term
    }

    pub(crate) fn set_exact_len(&self, n: u64) {
        if n != UNKNOWN_LEN {
            self.exact_len.store(n, Ordering::Relaxed);
        }
    }

    /// Open a replayable iterator yielding deduplicated [`Perm::Gspo`] keys (`[g, s, p, o]`)
    /// in strictly ascending order.
    pub fn iter_keys(&self) -> Result<SortedKeyIter<'_>> {
        self.open_keys(None)
    }

    pub(crate) fn iter_keys_checked<'a>(
        &'a self,
        poll: &'a RunPoll<'_>,
    ) -> Result<CheckedKeys<'a>> {
        Ok(CheckedKeys {
            keys: self.open_keys(Some(poll))?,
            poll,
        })
    }

    fn open_keys(&self, poll: Option<&RunPoll<'_>>) -> Result<SortedKeyIter<'_>> {
        match &self.storage {
            Storage::Memory(keys) => Ok(SortedKeyIter {
                inner: KeyIterInner::Memory(keys.iter()),
            }),
            Storage::Disk {
                runs,
                io_buf_bytes,
                block_rows,
                ..
            } => {
                let mut cursors = Vec::with_capacity(runs.len());
                for r in runs {
                    cursors.push(Cursor::inline_with_bounds(
                        &r.path,
                        *io_buf_bytes,
                        *block_rows,
                        Some(r.len),
                    )?);
                }
                Ok(SortedKeyIter {
                    inner: KeyIterInner::Disk(DedupMerge::new(cursors, poll)?),
                })
            }
        }
    }

    /// Open a replayable iterator yielding deduplicated `[s, p, o, g]` quads in strictly
    /// ascending [`Perm::Gspo`] order.
    pub fn iter(&self) -> Result<SortedQuadIter<'_>> {
        Ok(SortedQuadIter {
            inner: self.iter_keys()?,
        })
    }
}

/// All sides of a replacement share one counter. Charge rows on read, including
/// the initial heap heads and every duplicate consumed to produce a single key.
pub(crate) struct RunPoll<'a> {
    since_check: Cell<u64>,
    check: &'a dyn Fn() -> Result<()>,
}

impl<'a> RunPoll<'a> {
    pub(crate) fn new(check: &'a dyn Fn() -> Result<()>) -> Self {
        Self {
            since_check: Cell::new(0),
            check,
        }
    }

    #[inline]
    pub(crate) fn step(&self) -> Result<()> {
        let n = self.since_check.get() + 1;
        if n == super::INTERRUPT_EVERY {
            self.since_check.set(0);
            (self.check)()
        } else {
            self.since_check.set(n);
            Ok(())
        }
    }
}

pub(crate) struct CheckedKeys<'a> {
    keys: SortedKeyIter<'a>,
    poll: &'a RunPoll<'a>,
}

impl Iterator for CheckedKeys<'_> {
    type Item = Result<Key>;

    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.keys.inner {
            KeyIterInner::Memory(it) => it.next().map(|&k| self.poll.step().map(|()| k)),
            KeyIterInner::Disk(merge) => merge.next_key(Some(self.poll)).transpose(),
        }
    }
}

struct DedupMerge {
    cursors: Vec<Cursor>,
    /// Single scoped block decoder shared by every inline cursor in this merge so
    /// zstd's C decompression context is bounded to one instance and freed on
    /// exhaustion, error, or drop.
    decoder: Option<codec::BlockDecoder>,
    heap: BinaryHeap<Reverse<(Key, usize)>>,
    failed: bool,
}

impl DedupMerge {
    #[inline]
    fn read_key(
        cursor: &mut Cursor,
        decoder: &mut codec::BlockDecoder,
        poll: Option<&RunPoll<'_>>,
    ) -> Result<Option<Key>> {
        let key = cursor.next_with_decoder(decoder)?;
        if key.is_some()
            && let Some(poll) = poll
        {
            poll.step()?;
        }
        Ok(key)
    }

    fn new(mut cursors: Vec<Cursor>, poll: Option<&RunPoll<'_>>) -> Result<Self> {
        if cursors.is_empty() {
            return Ok(Self {
                cursors,
                decoder: None,
                heap: BinaryHeap::new(),
                failed: false,
            });
        }
        let mut decoder = codec::BlockDecoder::new()?;
        let mut heap = BinaryHeap::new();
        if cursors.len() > 1 {
            heap.reserve(cursors.len());
            for (i, c) in cursors.iter_mut().enumerate() {
                if let Some(k) = Self::read_key(c, &mut decoder, poll)? {
                    heap.push(Reverse((k, i)));
                }
            }
            if heap.is_empty() {
                return Ok(Self {
                    cursors,
                    decoder: None,
                    heap,
                    failed: false,
                });
            }
        }
        Ok(Self {
            cursors,
            decoder: Some(decoder),
            heap,
            failed: false,
        })
    }

    #[inline]
    fn next_key(&mut self, poll: Option<&RunPoll<'_>>) -> Result<Option<Key>> {
        if self.failed || self.cursors.is_empty() {
            return Ok(None);
        }
        let Some(decoder) = self.decoder.as_mut() else {
            return Ok(None);
        };
        if self.cursors.len() == 1 {
            return match Self::read_key(&mut self.cursors[0], decoder, poll) {
                Ok(Some(v)) => Ok(Some(v)),
                Ok(None) => {
                    self.decoder = None;
                    Ok(None)
                }
                Err(e) => {
                    self.failed = true;
                    self.decoder = None;
                    Err(e)
                }
            };
        }
        let k = {
            let Some(mut top) = self.heap.peek_mut() else {
                self.decoder = None;
                return Ok(None);
            };
            let Reverse((k, i)) = *top;
            match Self::read_key(&mut self.cursors[i], decoder, poll) {
                Ok(Some(n)) => *top = Reverse((n, i)),
                Ok(None) => {
                    PeekMut::pop(top);
                }
                Err(e) => {
                    self.failed = true;
                    self.decoder = None;
                    return Err(e);
                }
            }
            k
        };
        // Advance every other run whose head equals `k` so output is strictly deduplicated.
        while let Some(mut next_top) = self.heap.peek_mut() {
            if next_top.0.0 != k {
                break;
            }
            let j = next_top.0.1;
            match Self::read_key(&mut self.cursors[j], decoder, poll) {
                Ok(Some(n)) => *next_top = Reverse((n, j)),
                Ok(None) => {
                    PeekMut::pop(next_top);
                }
                Err(e) => {
                    self.failed = true;
                    self.decoder = None;
                    return Err(e);
                }
            }
        }
        if self.heap.is_empty() {
            self.decoder = None;
        }
        Ok(Some(k))
    }
}

enum KeyIterInner<'a> {
    Memory(std::slice::Iter<'a, Key>),
    Disk(DedupMerge),
}

/// Replayable iterator over deduplicated [`Perm::Gspo`] keys (`[g, s, p, o]`) in strictly
/// ascending order.
pub struct SortedKeyIter<'a> {
    inner: KeyIterInner<'a>,
}

impl Iterator for SortedKeyIter<'_> {
    type Item = Result<Key>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match &mut self.inner {
            KeyIterInner::Memory(it) => it.next().copied().map(Ok),
            KeyIterInner::Disk(merge) => merge.next_key(None).transpose(),
        }
    }
}

impl FusedIterator for SortedKeyIter<'_> {}

/// Replayable iterator over deduplicated `[s, p, o, g]` quads in strictly ascending
/// [`Perm::Gspo`] order.
pub struct SortedQuadIter<'a> {
    inner: SortedKeyIter<'a>,
}

impl Iterator for SortedQuadIter<'_> {
    type Item = Result<[Id; 4]>;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        self.inner.next().map(|r| r.map(|k| Perm::Gspo.to_quad(&k)))
    }
}

impl FusedIterator for SortedQuadIter<'_> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::{BudgetKind, Error};

    fn make_quad(g: i64, s: i64, p: i64, o: i64) -> [Id; 4] {
        [
            Id::from_i64(s).unwrap(),
            Id::from_i64(p).unwrap(),
            Id::from_i64(o).unwrap(),
            Id::from_i64(g).unwrap(),
        ]
    }

    #[test]
    fn overflowing_spool_does_not_finish_as_an_empty_replacement() {
        let mut spooler = SortedQuadSpooler::with_defaults();
        spooler.pushed = UNKNOWN_LEN - 1;
        assert!(spooler.push(make_quad(1, 2, 3, 4)).is_err());
        assert!(spooler.is_poisoned());
        assert!(spooler.finish().is_err());
    }

    #[test]
    fn interrupted_batch_cannot_finish_as_a_partial_replacement() {
        let mut spooler = SortedQuadSpooler::with_defaults();
        let rows = [make_quad(1, 2, 3, 4); crate::builder::INTERRUPT_EVERY as usize];
        let err = spooler
            .push_slice_checked(&rows, || Err(Error::Cancelled))
            .unwrap_err();
        assert!(matches!(err, Error::Cancelled));
        assert!(spooler.pushed_quads() > 0);
        assert!(spooler.is_poisoned());
        assert!(spooler.finish().is_err());
    }

    #[test]
    fn empty_spooler_creates_no_temp_dir_and_yields_nothing() {
        let parent = tempfile::tempdir().unwrap();
        let spooler = SortedQuadSpooler::new(QuadRunOptions {
            max_run_quads: 4,
            max_merge_fan_in: 2,
            temp_dir: Some(parent.path().to_path_buf()),
            ..Default::default()
        });
        assert!(spooler.temp_dir_path().is_none());
        let runs = spooler.finish().unwrap();
        assert!(runs.is_empty());
        assert!(!runs.is_spilled());
        assert_eq!(runs.exact_len(), Some(0));
        assert_eq!(runs.run_count(), 0);
        assert!(runs.temp_dir_path().is_none());
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
        let got: Vec<_> = runs.iter().unwrap().collect::<Result<_>>().unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn in_memory_spooler_sorts_dedups_and_replays_without_disk() {
        let parent = tempfile::tempdir().unwrap();
        let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
            max_run_quads: 64,
            max_merge_fan_in: 4,
            temp_dir: Some(parent.path().to_path_buf()),
            ..Default::default()
        });
        let input = vec![
            make_quad(2, 10, 1, 5),
            make_quad(1, 20, 2, 3),
            make_quad(2, 10, 1, 5),
            make_quad(1, 5, 1, 9),
            make_quad(1, 20, 2, 3),
        ];
        spooler.push_slice(&input).unwrap();
        let runs = spooler.finish().unwrap();
        assert!(!runs.is_spilled());
        assert_eq!(runs.exact_len(), Some(3));
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);

        let mut want: Vec<Key> = input.iter().map(|q| Perm::Gspo.to_key(q)).collect();
        want.sort_unstable();
        want.dedup();
        for _ in 0..3 {
            let got: Vec<Key> = runs.iter_keys().unwrap().collect::<Result<_>>().unwrap();
            assert_eq!(got, want);
        }
    }

    #[test]
    fn multi_run_spilled_compaction_dedups_across_runs_replays_and_cleans_up() {
        let parent = tempfile::tempdir().unwrap();
        let g = Id::from_i64(42).unwrap();
        let mut raw = Vec::new();
        let mut x = 0x9e37_79b9_7f4a_7c15u64;
        // Generate 3,500 quads with deliberate duplicates spread across different chunks.
        for i in 0..3_500u64 {
            x = x
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let s = Id::from_i64(((x >> 40) % 120) as i64).unwrap();
            let p = Id::from_i64(((x >> 24) % 12) as i64).unwrap();
            let o = Id::from_i64(((x >> 8) % 30) as i64).unwrap();
            raw.push([s, p, o, g]);
            if i % 7 == 0 {
                // Cross-run duplicate referencing an earlier quad.
                raw.push(raw[(i as usize) / 7]);
            }
        }
        let mut want: Vec<Key> = raw.iter().map(|q| Perm::Gspo.to_key(q)).collect();
        want.sort_unstable();
        want.dedup();

        for (max_run_quads, max_merge_fan_in) in [(17, 2), (31, 3), (128, 4)] {
            let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
                max_run_quads,
                max_merge_fan_in,
                merge_io_buf_bytes: 4096,
                max_disk_bytes: None,
                temp_dir: Some(parent.path().to_path_buf()),
                ..Default::default()
            });
            spooler.extend_quads(raw.iter().copied()).unwrap();
            assert!(spooler.spilled_runs() > 0);
            let runs = spooler.finish().unwrap();
            assert!(runs.is_spilled());
            assert!(runs.run_count() <= max_merge_fan_in);
            assert!(runs.disk_bytes() > 0);
            assert!(runs.peak_disk_bytes() >= runs.disk_bytes());
            assert_eq!(runs.only_graph(), Some(g));
            assert!(runs.all_in_graph(g));
            let temp_path = runs.temp_dir_path().unwrap().to_path_buf();
            assert!(temp_path.is_dir());

            // Replay 3 times and confirm identical strictly ascending deduplicated output.
            for pass in 0..3 {
                let got_keys: Vec<Key> = runs.iter_keys().unwrap().collect::<Result<_>>().unwrap();
                assert_eq!(
                    got_keys, want,
                    "pass {pass}, max_run_quads={max_run_quads}, fan_in={max_merge_fan_in}"
                );
                let got_quads: Vec<[Id; 4]> = runs.iter().unwrap().collect::<Result<_>>().unwrap();
                let want_quads: Vec<[Id; 4]> = want.iter().map(|k| Perm::Gspo.to_quad(k)).collect();
                assert_eq!(got_quads, want_quads);
            }
            drop(runs);
            assert!(
                !temp_path.exists(),
                "temp run directory must be deleted on drop"
            );
        }
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn disk_budget_and_dropped_spooler_clean_up_temp_files() {
        let parent = tempfile::tempdir().unwrap();
        let g = Id::from_i64(7).unwrap();
        // 1. Dropping an unfinished spooler cleans up spilled run files.
        let temp_path = {
            let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
                max_run_quads: 8,
                max_merge_fan_in: 4,
                temp_dir: Some(parent.path().to_path_buf()),
                ..Default::default()
            });
            for i in 0..64i64 {
                spooler
                    .push([
                        Id::from_i64(i).unwrap(),
                        Id::from_i64(1).unwrap(),
                        Id::from_i64(i * 3).unwrap(),
                        g,
                    ])
                    .unwrap();
            }
            let p = spooler.temp_dir_path().unwrap().to_path_buf();
            assert!(p.is_dir());
            p
        };
        assert!(!temp_path.exists());
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);

        // 2. Exceeding `max_disk_bytes` returns `BudgetExceeded(Spill)` and cleans up on drop.
        {
            let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
                max_run_quads: 8,
                max_merge_fan_in: 4,
                max_disk_bytes: Some(16),
                temp_dir: Some(parent.path().to_path_buf()),
                ..Default::default()
            });
            let mut err = None;
            for i in 0..64i64 {
                if let Err(e) = spooler.push([
                    Id::from_i64(i).unwrap(),
                    Id::from_i64(1).unwrap(),
                    Id::from_i64(i).unwrap(),
                    g,
                ]) {
                    err = Some(e);
                    break;
                }
            }
            assert!(
                matches!(
                    err,
                    Some(Error::BudgetExceeded(Budget {
                        kind: BudgetKind::Spill,
                        ..
                    }))
                ),
                "expected Spill budget error, got {err:?}"
            );
        }
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);

        // 3. Cancellation during `finish_checked` fails and cleans up temp dir.
        {
            let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
                max_run_quads: 8,
                max_merge_fan_in: 2,
                temp_dir: Some(parent.path().to_path_buf()),
                ..Default::default()
            });
            for i in 0..40i64 {
                spooler
                    .push([
                        Id::from_i64(i).unwrap(),
                        Id::from_i64(2).unwrap(),
                        Id::from_i64(i).unwrap(),
                        g,
                    ])
                    .unwrap();
            }
            let res = spooler.finish_checked(|| Err(Error::Cancelled));
            assert!(matches!(res, Err(Error::Cancelled)));
        }
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn failed_spill_poisons_spooler_and_rejects_subsequent_push_and_finish() {
        let parent = tempfile::tempdir().unwrap();
        let g = Id::from_i64(9).unwrap();
        let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
            max_run_quads: 8,
            max_merge_fan_in: 4,
            max_disk_bytes: Some(16),
            temp_dir: Some(parent.path().to_path_buf()),
            ..Default::default()
        });
        let mut spill_err = None;
        for i in 0..32i64 {
            if let Err(e) = spooler.push([
                Id::from_i64(i).unwrap(),
                Id::from_i64(1).unwrap(),
                Id::from_i64(i * 7).unwrap(),
                g,
            ]) {
                spill_err = Some(e);
                break;
            }
        }
        assert!(matches!(
            spill_err,
            Some(Error::BudgetExceeded(Budget {
                kind: BudgetKind::Spill,
                ..
            }))
        ));
        assert!(spooler.is_poisoned());
        assert_eq!(spooler.buffered_quads(), 0);

        // Subsequent push, push_checked, push_slice, extend_quads, and finish must all fail.
        let extra = [
            Id::from_i64(999).unwrap(),
            Id::from_i64(1).unwrap(),
            Id::from_i64(999).unwrap(),
            g,
        ];
        assert!(matches!(spooler.push(extra), Err(Error::Invalid(_))));
        assert!(matches!(
            spooler.push_checked(extra, || Ok(())),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            spooler.push_slice(&[extra]),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(
            spooler.extend_quads([extra]),
            Err(Error::Invalid(_))
        ));
        assert!(matches!(spooler.finish(), Err(Error::Invalid(_))));
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn push_checked_and_extend_quads_checked_poll_cancellation_during_compaction() {
        use std::sync::atomic::AtomicUsize;

        let parent = tempfile::tempdir().unwrap();
        let g = Id::from_i64(11).unwrap();
        let calls = AtomicUsize::new(0);
        // Each batch is shorter than the polling interval. The merge of the two
        // crosses it, so the third check follows the two pre-spill checks.
        let check = || {
            let n = calls.fetch_add(1, Ordering::Relaxed) + 1;
            if n >= 3 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };

        let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
            max_run_quads: 17,
            max_merge_fan_in: 2,
            temp_dir: Some(parent.path().to_path_buf()),
            ..Default::default()
        });
        let first_batch: Vec<[Id; 4]> = (0..17i64)
            .map(|i| {
                [
                    Id::from_i64(i).unwrap(),
                    Id::from_i64(1).unwrap(),
                    Id::from_i64(i).unwrap(),
                    g,
                ]
            })
            .collect();
        spooler.extend_quads_checked(first_batch, check).unwrap();
        assert_eq!(spooler.spilled_runs(), 1);
        assert_eq!(calls.load(Ordering::Relaxed), 1);

        let second_batch: Vec<[Id; 4]> = (17..34i64)
            .map(|i| {
                [
                    Id::from_i64(i).unwrap(),
                    Id::from_i64(1).unwrap(),
                    Id::from_i64(i).unwrap(),
                    g,
                ]
            })
            .collect();
        let err = spooler
            .extend_quads_checked(second_batch, check)
            .unwrap_err();
        assert!(matches!(err, Error::Cancelled));
        assert!(calls.load(Ordering::Relaxed) >= 3);
        assert!(spooler.is_poisoned());
        assert!(matches!(spooler.finish(), Err(Error::Invalid(_))));
        assert_eq!(std::fs::read_dir(parent.path()).unwrap().count(), 0);
    }

    #[test]
    fn overlapping_runs_poll_during_compaction_before_32_distinct_keys() {
        let parent = tempfile::tempdir().unwrap();
        let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
            max_run_quads: 16,
            max_merge_fan_in: 2,
            temp_dir: Some(parent.path().to_path_buf()),
            ..Default::default()
        });
        let batch: Vec<_> = (0..16).map(|i| make_quad(1, i, 2, 3)).collect();
        spooler.push_slice(&batch).unwrap();
        assert_eq!(spooler.spilled_runs(), 1);
        // Allow the second spill. Merging the two runs consumes exactly 32
        // input rows but only produces 16 distinct keys.
        let spilled = std::cell::Cell::new(false);
        let result = spooler.push_slice_checked(&batch, || {
            if spilled.replace(true) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(spooler.is_poisoned());
        drop(spooler);
        assert_eq!(parent.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn cascading_compaction_polls_after_32_inputs_across_levels() {
        let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
            max_run_quads: 8,
            max_merge_fan_in: 2,
            ..Default::default()
        });
        let batch: Vec<_> = (0..8).map(|i| make_quad(1, i, 2, 3)).collect();
        for _ in 0..3 {
            spooler.push_slice(&batch).unwrap();
        }
        assert_eq!(spooler.spilled_runs(), 2);
        // Allow the fourth spill. Each level reads 16 rows and emits eight,
        // so the 32nd input is the last read of the second merge.
        let spilled = std::cell::Cell::new(false);
        let result = spooler.push_slice_checked(&batch, || {
            if spilled.replace(true) {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        assert!(matches!(result, Err(Error::Cancelled)));
        assert!(spooler.is_poisoned());
    }

    #[test]
    fn working_set_accounts_for_codec_encoder_and_decoder_overhead() {
        let opts = QuadRunOptions {
            max_run_quads: 16,
            max_block_rows: 16,
            max_merge_fan_in: 2,
            merge_io_buf_bytes: 4096,
            ..Default::default()
        };
        let per_cursor = runs::cursor_working_set_bytes(16, 4096)
            + size_of::<Cursor>()
            + size_of::<Reverse<(Key, usize)>>();
        let expected_compaction = 2 * per_cursor
            + runs::run_writer_working_set_bytes(16, 4096)
            + codec::decoder_working_set_bytes();
        assert_eq!(
            compaction_working_set_bytes(16, 2, 4096),
            expected_compaction
        );
        assert_eq!(opts.codec_working_set_bytes(), expected_compaction);

        let expected_replay = 2 * per_cursor + codec::decoder_working_set_bytes();
        assert_eq!(replay_working_set_bytes(16, 2, 4096), expected_replay);
        assert_eq!(opts.replay_working_set_bytes_for(2), expected_replay);
        assert!(expected_compaction >= expected_replay);

        // Under LZ4, 16-row blocks with fan-in 2 and 4 KiB I/O buffers must include the
        // 16 KiB LZ4 hash search table on top of the 3 * 4 KiB I/O buffers and block scratch.
        #[cfg(not(feature = "zstd"))]
        assert!(
            expected_compaction > 3 * 4096 + 16 * 1024,
            "16-row / fan-in 2 / 4 KiB compaction working set ({expected_compaction}) must include the 16 KiB LZ4 table"
        );

        // Spilled `SortedQuadRuns::replay_working_set_bytes()` matches `replay_working_set_bytes`.
        let g = Id::from_i64(5).unwrap();
        let mut spooler = SortedQuadSpooler::new(opts.clone());
        for i in 0..48i64 {
            spooler.push(make_quad(5, i, 1, i * 2)).unwrap();
        }
        let runs = spooler.finish().unwrap();
        assert!(runs.is_spilled());
        assert_eq!(runs.only_graph(), Some(g));
        assert_eq!(
            runs.replay_working_set_bytes(),
            replay_working_set_bytes(16, runs.run_count(), 4096)
        );
    }

    #[cfg(feature = "zstd")]
    #[test]
    fn spooler_and_runs_replay_release_zstd_contexts_within_budget_bounds() {
        std::thread::spawn(|| {
            assert_eq!(codec::live_thread_encoders(), 0);
            assert_eq!(codec::live_thread_decoders(), 0);
            assert!(!codec::thread_local_encoder_live());
            assert!(!codec::thread_local_decoder_live());
            codec::reset_thread_peak_codecs();

            let parent = tempfile::tempdir().unwrap();
            let mut spooler = SortedQuadSpooler::new(QuadRunOptions {
                max_run_quads: 16,
                max_block_rows: 8,
                max_merge_fan_in: 4,
                merge_io_buf_bytes: 4096,
                max_disk_bytes: None,
                temp_dir: Some(parent.path().to_path_buf()),
            });
            // Push enough quads to trigger multiple spills and a 4-way level compaction,
            // leaving >1 run in the finalized `SortedQuadRuns`.
            for i in 0..160i64 {
                spooler.push(make_quad(3, i, 1, i * 5)).unwrap();
            }
            let runs = spooler.finish().unwrap();
            assert!(runs.is_spilled());
            assert!(runs.run_count() >= 2);
            assert!(
                codec::peak_thread_encoders() <= 1,
                "spill and compaction must never hold more than one zstd encoder, saw {}",
                codec::peak_thread_encoders()
            );
            assert!(
                codec::peak_thread_decoders() <= 1,
                "4-way compaction must share one zstd decoder across all cursors, saw {}",
                codec::peak_thread_decoders()
            );
            // After `finish()`, neither encoder nor decoder context may remain live.
            assert_eq!(codec::live_thread_encoders(), 0);
            assert_eq!(codec::live_thread_decoders(), 0);
            assert!(!codec::thread_local_encoder_live());
            assert!(!codec::thread_local_decoder_live());

            // Partial replay: holds exactly one decoder while active across all runs,
            // and releases it immediately on early drop.
            {
                let mut iter = runs.iter_keys().unwrap();
                assert_eq!(codec::live_thread_encoders(), 0);
                assert_eq!(codec::live_thread_decoders(), 1);
                assert!(iter.next().transpose().unwrap().is_some());
                assert_eq!(codec::live_thread_decoders(), 1);
                assert!(!codec::thread_local_decoder_live());
            }
            assert_eq!(codec::live_thread_decoders(), 0);
            assert!(!codec::thread_local_decoder_live());

            // Full replay: releases the decoder as soon as the stream reaches EOF, even
            // before the iterator itself is dropped.
            {
                let mut iter = runs.iter_keys().unwrap();
                assert_eq!(codec::live_thread_decoders(), 1);
                let mut count = 0usize;
                for item in &mut iter {
                    item.unwrap();
                    count += 1;
                }
                assert_eq!(count, 160);
                assert_eq!(
                    codec::live_thread_decoders(),
                    0,
                    "exhausted replay iterator must release its zstd decoder immediately"
                );
            }
            assert_eq!(codec::live_thread_encoders(), 0);
            assert_eq!(codec::live_thread_decoders(), 0);
            assert!(!codec::thread_local_encoder_live());
            assert!(!codec::thread_local_decoder_live());
        })
        .join()
        .unwrap();
    }
}
