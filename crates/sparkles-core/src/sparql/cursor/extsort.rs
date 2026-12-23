//! External merge sort for a cursor's blocking ORDER BY and Sort (X08 §6.4).
//!
//! The sort reads its input into a charged buffer. When the buffer reaches its share of
//! the memory budget, or a charge for it fails, the buffer is sorted with the in-memory
//! sort and written to a spill file as a run. The merge evaluates an ORDER BY key that
//! is a pure expression again on each frame it reads, so its computed values are never
//! interned and need no memory beyond the frame. An impure key, such as one that calls
//! RAND, is evaluated once before its run is sorted into a hidden key column that the
//! run keeps, so the merge compares the values the sort compared.
//! Runs are merged at most [`FAN_IN`] at a time, each with one frame in memory, and
//! more runs merge in passes. Equal keys keep their input order: a run holds earlier
//! input than every later run, and the merge takes the earliest run on a tie. An input
//! that fits never touches the disk and sorts as before.
use super::{Buffer, capacity_bytes, merge};
use crate::error::Result;
use crate::id::Id;
use crate::sparql::ctx::{Ctx, OwnedCharge, is_memory_refusal};
use crate::sparql::exec;
use crate::sparql::expr::Expr;
use crate::sparql::exprcache::Report;
use crate::sparql::plan::{Kind, Node};
use crate::sparql::sortkey::SortKey;
use crate::sparql::table::VarId;
use crate::spill::{QuerySpill, SpillKind, SpillReader, SpillRun, SpillWriter};
use std::cmp::Ordering;
use std::sync::Arc;

/// The most runs merged at once.
pub(super) const FAN_IN: usize = 64;
/// Stop opening input files well before a final merge. One additional
/// descriptor is needed for the writer during compaction.
const LIVE_RUNS: usize = 32;
/// The least buffer that a run holds before it is written.
const MIN_RUN_BYTES: u64 = 64 << 10;
/// The fewest rows a run holds unless its input ends.
const MIN_PIECE_ROWS: usize = 256;
/// The minimum target frame size. Short runs can use smaller frames.
const MIN_FRAME_ROWS: usize = 64;

/// Whether a blocking node can sort externally: a Sort, or an ORDER BY including a large top-k.
pub(super) fn eligible(node: &Node) -> bool {
    node.children.len() == 1
        && match &node.kind {
            Kind::Sort(_) => true,
            Kind::OrderBy { keys, limit } => {
                limit.is_none() || !keys.iter().any(|(key, _)| key.has_exists())
            }
            _ => false,
        }
}

/// How two rows of a run compare.
enum Keys {
    /// Raw id order on these columns, for a Sort.
    Raw(Vec<usize>),
    /// ORDER BY: each key and its direction, over a run's columns `vars`.
    Values {
        keys: Vec<(Key, bool)>,
        vars: Vec<VarId>,
    },
}

/// Where an ORDER BY key's values come from in a run.
enum Key {
    /// The value of the id in this column.
    Column(usize),
    /// A pure expression over the run's columns.
    Expr { expr: Expr, exact: bool },
}

impl Key {
    fn expression(expr: Expr) -> Self {
        let exact = cfg!(feature = "geo") && !expr.parallel_order_key();
        Self::Expr { expr, exact }
    }
}

/// Credit follows a file through every pass. While producing a merged file
/// both its key and the keys of every input are live.
struct Run {
    depth: usize,
    file: Arc<SpillRun>,
    _credit: OwnedCharge,
}

pub(super) struct External {
    query: Arc<QuerySpill>,
    /// The input's variables and then the hidden key columns.
    columns: Vec<VarId>,
    /// How many of `columns` are the input's.
    width: usize,
    /// The expressions of the hidden key columns.
    hidden: Vec<Expr>,
    /// The node that sorts one run in memory, on the key columns.
    sort: Node,
    keys: Keys,
    runs: Vec<Run>,
    internal: bool,
    /// The sort footprint at which a run is written.
    threshold: u64,
    /// The rows of a run's frames, which let [`FAN_IN`] frames share a quarter of the
    /// room the query had when the sort started.
    frame_rows: usize,
    merge: Option<Merger>,
    // Runs sort all their input. Only the final merge may truncate.
    remaining: usize,
    /// What the plan reports.
    pub(super) written: u64,
    pub(super) run_count: usize,
    pub(super) passes: usize,
}

impl External {
    /// An external sort for the blocking `node`, or `None` when the query has no spill.
    pub(super) fn new(ctx: &Ctx, node: &Node, input: &[VarId]) -> Option<Self> {
        let query = ctx.spill.clone()?;
        let mut columns = input.to_vec();
        let mut hidden = Vec::new();
        let mut sort = node.clone();
        sort.children.clear();
        let keys = match &node.kind {
            Kind::Sort(vars) => Keys::Raw(
                vars.iter()
                    .filter_map(|v| input.iter().position(|x| x == v))
                    .collect(),
            ),
            Kind::OrderBy { keys, .. } => {
                let mut sorted = Vec::with_capacity(keys.len());
                let mut rewritten = Vec::with_capacity(keys.len());
                for (i, (expr, asc)) in keys.iter().enumerate() {
                    let key = match expr {
                        Expr::Var(v) if input.contains(v) => {
                            Key::Column(input.iter().position(|x| x == v).expect("an input column"))
                        }
                        _ if crate::sparql::exprcache::impurity(expr).is_none() => {
                            Key::expression(expr.clone())
                        }
                        _ => {
                            let var = ctx.var(&format!("\u{1}spill key {i}"));
                            columns.push(var);
                            hidden.push(expr.clone());
                            Key::Column(columns.len() - 1)
                        }
                    };
                    rewritten.push(match &key {
                        Key::Column(c) => (Expr::Var(columns[*c]), *asc),
                        Key::Expr { expr, .. } => (expr.clone(), *asc),
                    });
                    sorted.push((key, *asc));
                }
                sort.kind = Kind::OrderBy {
                    keys: rewritten,
                    limit: None,
                };
                Keys::Values {
                    keys: sorted,
                    vars: columns.clone(),
                }
            }
            _ => return None,
        };
        sort.vars = columns.clone();
        Some(Self {
            query,
            width: input.len(),
            columns,
            hidden,
            sort,
            keys,
            runs: Vec::new(),
            internal: false,
            threshold: 0,
            frame_rows: crate::spill::FRAME_ROWS,
            merge: None,
            remaining: match node.kind {
                Kind::OrderBy { limit: Some(k), .. } => k,
                _ => usize::MAX,
            },
            written: 0,
            run_count: 0,
            passes: 0,
        })
    }

    pub(super) fn spilled(&self) -> bool {
        !self.runs.is_empty() || self.merge.is_some()
    }

    /// Fix the memory of a run's sort from the room the query has when its input
    /// starts. Half of the room is left for the operators around the sort.
    pub(super) fn start(&mut self, ctx: &Ctx) {
        if self.threshold == 0 {
            let room = ctx.memory_room();
            self.threshold = (room / 2).max(MIN_RUN_BYTES);
            let per_head = (room / 4) / (FAN_IN as u64 * self.row_bytes());
            self.frame_rows = usize::try_from(per_head).map_or(crate::spill::FRAME_ROWS, |rows| {
                rows.clamp(MIN_FRAME_ROWS, crate::spill::FRAME_ROWS)
            });
        }
    }

    /// Allow for the transient old and new input, reordered columns, indices,
    /// decoded keys and hidden columns. The incoming batch is already charged.
    fn full(&self, ctx: &Ctx, input: &Buffer, incoming: usize) -> bool {
        let len = input.table.len.saturating_add(incoming);
        if len == 0 {
            return false;
        }
        let width = input.table.width().max(1) as u64;
        let paid = input.charge.bytes();
        let capacity = if input.table.cols.iter().any(|c| c.capacity() < len) {
            len.checked_next_power_of_two().unwrap_or(len)
        } else {
            len
        };
        let data = (capacity as u64).saturating_mul(width * 8).max(paid);
        let peak = data.saturating_mul(3).saturating_add(1024).saturating_add(
            (len as u64)
                .saturating_mul(32 + 24 * self.hidden.len() as u64 + self.key_work_bytes(len)),
        );
        let room = ctx.memory_room().saturating_add(paid);
        let spill_room = room
            .saturating_sub(self.writer_bytes())
            .saturating_sub(self.run_bytes());
        // Keep the in-memory path until the input outgrows its share.
        // Affording one writer says nothing about the next run or its keys.
        // Once spilled, every remaining row must go through a writer.
        let available = if self.spilled() {
            spill_room
        } else {
            spill_room.max(room / 2)
        };
        data > 256 << 20 || peak >= self.threshold.min(available)
    }

    /// Run sizing is a hint. Each decoder separately admits any heap
    /// payloads, and falls back to smaller pieces under pressure.
    fn key_work_bytes(&self, len: usize) -> u64 {
        // A short run evaluates row by row and keeps its original
        // per-key allowance. Only bulk sorts use the distinct decoder.
        if len < crate::sparql::exprcache::MIN_ROWS {
            return 160 * self.key_count() as u64;
        }
        let slot = size_of::<Option<crate::sparql::value::Value>>();
        let ids = 2 * size_of::<Id>() + size_of::<u32>();
        let lookup = size_of::<(u8, u64)>() + size_of::<crate::vocab::numeric::Numeric>();
        (slot + ids + lookup) as u64 * self.key_count() as u64
    }

    fn raw_scratch_bytes(bytes: u64, rows: usize) -> u64 {
        bytes
            .saturating_mul(2)
            .saturating_add(rows as u64 * 24 + 1024)
    }

    fn writer_bytes(&self) -> u64 {
        self.frame_writer_bytes(self.frame_rows)
    }

    fn frame_writer_bytes(&self, rows: usize) -> u64 {
        // The column slices of the sorted piece and its current chunk coexist.
        self.query
            .frame_writer_bytes(self.columns.len(), rows)
            .saturating_add(
                (self.columns.len() as u64).saturating_mul(2 * size_of::<&[Id]>() as u64),
            )
    }

    fn run_bytes(&self) -> u64 {
        // Include the Arc header and capacity for run handles during Vec growth.
        self.merge_run_bytes() + 3 * size_of::<Run>() as u64
    }

    /// During a merge the pass admits the old and new vectors separately.
    /// Each file needs only one handle for the group or final run list.
    fn merge_run_bytes(&self) -> u64 {
        let bytes = size_of::<SpillRun>() + 2 * size_of::<usize>() + size_of::<Run>();
        bytes as u64 + self.query.file_key_bytes()
    }

    /// The bytes a decoded row of a run takes in the merge, with its key values.
    fn row_bytes(&self) -> u64 {
        // Every head keeps the SortKey slots as well as their variable payloads.
        // Head::load admits the actual payload, including values larger than this
        // estimate. Raw ID comparisons need neither slots nor decoded values.
        let keys = match &self.keys {
            Keys::Raw(_) => 0,
            Keys::Values { keys, .. } => keys.len() as u64 * (size_of::<SortKey>() as u64 + 64),
        };
        self.columns.len() as u64 * 8 + keys + 8
    }

    /// Sort `input` and write it as runs. The rows are sorted in pieces that the room
    /// left now should hold, and a piece that still runs out of memory is tried again
    /// at half its size, while the input stays in its buffer.
    pub(super) fn write_run(&mut self, ctx: &Arc<Ctx>, input: Buffer) -> Result<()> {
        let Buffer {
            mut table,
            mut charge,
        } = input;
        if table.is_empty() {
            return Ok(());
        }
        let mut report = Report::default();
        // Impure keys are evaluated once on the whole buffer, before the rows move.
        for (expr, &var) in self.hidden.iter().zip(&self.columns[self.width..]) {
            charge.resize(capacity_bytes(&table).saturating_add(table.len as u64 * 8 + 64))?;
            let column = exec::compute_column(ctx, &table, expr, &mut report)?;
            table.vars.push(var);
            table.cols.push(column);
        }
        charge.resize(capacity_bytes(&table))?;
        let per_row = (self.columns.len() as u64 * 24 + 32 + self.key_work_bytes(table.len)).max(1);
        let mut piece = usize::MAX;
        let mut at = 0;
        while at < table.len {
            // A failed merge cannot be retried as a smaller sort piece.
            if self.runs.len() == LIVE_RUNS {
                self.compact(ctx)?;
            }
            // Earlier pieces may have grown the value cache or retained run handles.
            let fit = usize::try_from(
                ctx.memory_room()
                    .saturating_sub(self.writer_bytes())
                    .saturating_sub(self.run_bytes())
                    / 2
                    / per_row,
            )
            .unwrap_or(usize::MAX);
            let n = piece.min(fit.max(MIN_PIECE_ROWS)).min(table.len - at);
            match self.sort_piece(ctx, &table, at..at + n, &mut report) {
                Ok(()) => at += n,
                Err(error)
                    if is_memory_refusal(&error)
                        && n > MIN_PIECE_ROWS
                        && ctx.check_memory_failure().is_ok() =>
                {
                    piece = (n / 2).max(MIN_PIECE_ROWS);
                }
                Err(error) => return Err(error),
            }
        }
        drop(table);
        drop(charge);
        Ok(())
    }

    /// Copy `rows` of `table`, sort them in memory and write them as one run.
    fn sort_piece(
        &mut self,
        ctx: &Arc<Ctx>,
        table: &crate::sparql::table::Table,
        rows: std::ops::Range<usize>,
        report: &mut Report,
    ) -> Result<()> {
        let n = rows.len();
        let mut piece = Buffer::new(ctx, &table.vars, n)?;
        for (to, from) in piece.table.cols.iter_mut().zip(&table.cols) {
            to.extend_from_slice(&from[rows.clone()]);
        }
        piece.table.len = n;
        piece.reconcile()?;
        // Sorting and encoding are separate peaks. The charged input, pending
        // batch and sorted piece stay live, but the writer never needs the
        // sort's indices, reordered copies or decoded keys.
        let mut raw = matches!(self.keys, Keys::Raw(_))
            .then(|| ctx.charge(Self::raw_scratch_bytes(piece.charge.bytes(), n)))
            .transpose()?;
        if self.internal {
            self.sort_internal(ctx, &mut piece)?;
        } else {
            piece.table = exec::sort_run(ctx, &self.sort, piece.table, report)?;
        }
        // Raw Sort can add order metadata. Keep that part of its credit.
        piece
            .charge
            .resize_with(capacity_bytes(&piece.table), &mut raw)?;
        drop(raw);

        let sorted = &piece.table;
        let frame_rows = self.frame_rows.min(sorted.len);
        let credit = OwnedCharge::new(ctx, self.run_bytes())?;
        let _writer = ctx.charge(self.frame_writer_bytes(frame_rows))?;
        let columns: Vec<&[Id]> = self
            .columns
            .iter()
            .map(|v| {
                let c = sorted.col_of(*v).expect("a run column");
                sorted.cols[c].as_slice()
            })
            .collect();
        let mut writer = self.query.create(SpillKind::SortRun, self.columns.len())?;
        writer.set_frame_rows(frame_rows);
        let mut at = 0;
        while at < sorted.len {
            ctx.check()?;
            let n = (sorted.len - at).min(crate::spill::FRAME_ROWS * 16);
            let part: Vec<&[Id]> = columns.iter().map(|c| &c[at..at + n]).collect();
            writer.write(&part, n)?;
            at += n;
        }
        let run = writer.finish()?;
        self.runs
            .try_reserve(1)
            .map_err(|_| ctx.memory_exceeded(u64::MAX))?;
        self.written = self.written.saturating_add(run.bytes());
        self.run_count += 1;
        self.runs.push(Run {
            depth: 0,
            file: Arc::new(run),
            _credit: credit,
        });
        Ok(())
    }

    /// A compact raw frame saves repeated spill headers. Allow for both
    /// writing it now and reading a group of such frames on the next pass
    /// alongside a writer using the original short frame size.
    fn merge_frame_rows(&self, ctx: &Ctx, group: &[Run], original: usize, fan_in: usize) -> usize {
        let largest = group
            .iter()
            .map(|run| run.file.max_frame_rows())
            .max()
            .expect("a merge group has at least two runs")
            .clamp(1, self.frame_rows);
        // Decoded ORDER BY payloads have no fixed bound per row.
        if !matches!(self.keys, Keys::Raw(_)) {
            return largest;
        }
        let short = largest.min(original);
        if short == self.frame_rows {
            return short;
        }
        let width = self.columns.len();
        let output = |rows| {
            self.frame_writer_bytes(rows)
                .saturating_add(crate::sparql::ctx::table_bytes(rows, width))
                .saturating_add(width as u64 * 40 + 128)
        };
        let head = |rows: usize, payload: u64| {
            payload
                .saturating_add(width as u64 * size_of::<Vec<Id>>() as u64 + 256)
                .saturating_add((rows as u64).saturating_mul(width as u64 * 8))
        };
        let mut rows = 0u64;
        let mut now = Merger::structure_bytes(group.len())
            .saturating_add(SpillReader::decode_scratch_bytes(largest));
        for run in group {
            rows = rows.saturating_add(run.file.rows());
            let n = run.file.max_frame_rows();
            let bytes = run
                .file
                .bytes()
                .min(self.query.frame_payload_bytes(width, n));
            now = now.saturating_add(head(n, bytes));
        }
        let compact = rows.min(self.frame_rows as u64) as usize;
        // Bound every future head by the largest frame we could be
        // introducing. One reader at a time needs varints and a temporary
        // decode column alongside the IDs and retained compressed payloads.
        let bound = compact.max(original);
        let payload = self.query.frame_payload_bytes(width, bound);
        let later = output(original)
            .saturating_add(Merger::structure_bytes(fan_in))
            .saturating_add(head(bound, payload).saturating_mul(fan_in as u64))
            .saturating_add(SpillReader::decode_scratch_bytes(bound));
        let room = ctx.memory_room();
        if later <= room && now.saturating_add(output(compact)) <= room {
            compact
        } else {
            short
        }
    }

    // DISTINCT tuples are scratch space. Their caller admits the raw
    // permutation and duplicate columns. Only the GROUP result is output.
    fn sort_internal(&self, ctx: &Ctx, piece: &mut Buffer) -> Result<()> {
        ctx.check()?;
        ctx.check_rows(piece.table.len)?;
        piece.table.sort_by_vars(&self.columns);
        ctx.check()
    }

    // Merge the shallowest adjacent siblings first. Equal-depth pairs
    // carry to the next level, so appending many runs does not repeatedly
    // rewrite a large prefix. Adjacency preserves ties. Use two inputs
    // during ingestion since the unsorted buffer is still charged.
    fn compact(&mut self, ctx: &Arc<Ctx>) -> Result<()> {
        ctx.check()?;
        let at = self
            .runs
            .windows(2)
            .enumerate()
            .min_by_key(|(_, pair)| {
                let (a, b) = (pair[0].depth, pair[1].depth);
                (a != b, a.max(b))
            })
            .expect("at least two runs")
            .0;
        let _handles = ctx.charge((2 * size_of::<Run>()) as u64)?;
        let pair: Vec<_> = self.runs.drain(at..at + 2).collect();
        let original = pair.iter().map(|r| r.file.max_frame_rows()).max().unwrap();
        let merged = self.merge_group(ctx, pair, original, 2, self.run_bytes())?;
        self.passes = self.passes.max(merged.depth);
        self.runs.insert(at, merged);
        Ok(())
    }

    fn merge_group(
        &mut self,
        ctx: &Arc<Ctx>,
        group: Vec<Run>,
        original: usize,
        fan_in: usize,
        credit_bytes: u64,
    ) -> Result<Run> {
        let depth = group.iter().map(|r| r.depth).max().unwrap() + 1;
        let credit = OwnedCharge::new(ctx, credit_bytes)?;
        let short = group
            .iter()
            .map(|r| usize::from(r.file.source_frame_rows))
            .max()
            .expect("nonempty merge group");
        let frame_rows = self.merge_frame_rows(ctx, &group, original, fan_in);
        let _writer = ctx.charge(self.frame_writer_bytes(frame_rows))?;
        let mut out = Buffer::new(ctx, &self.columns, frame_rows)?;
        let mut merger = Merger::new(ctx, group, &self.keys, self.columns.len())?;
        let mut writer = self.query.create(SpillKind::SortRun, self.columns.len())?;
        merger.write(
            ctx,
            &self.keys,
            &mut out.table.cols,
            &mut writer,
            short,
            frame_rows,
        )?;
        let mut run = writer.finish()?;
        run.source_frame_rows = short as u16;
        self.written = self.written.saturating_add(run.bytes());
        Ok(Run {
            depth,
            file: Arc::new(run),
            _credit: credit,
        })
    }

    /// Merge the runs down to [`FAN_IN`] or to what memory holds, then start the
    /// final merge.
    pub(super) fn finish(&mut self, ctx: &Arc<Ctx>) -> Result<()> {
        // On a failed pass drop every remaining input and partial output.
        let mut runs = std::mem::take(&mut self.runs);
        // A compact output must not raise the minimum writer size on
        // later passes. Remember the largest frame before any coalescing.
        let mut original = 1;
        for chunk in runs.chunks(1024) {
            ctx.check()?;
            for run in chunk {
                original = original.max(run.file.max_frame_rows());
            }
            if original >= self.frame_rows {
                break;
            }
        }
        let frame = (self.frame_rows as u64)
            .saturating_mul(self.row_bytes())
            .saturating_add(4096);
        loop {
            ctx.check()?;
            let room = ctx
                .memory_room()
                .saturating_sub(self.writer_bytes())
                .saturating_sub(self.run_bytes());
            let fan_in = ((room / 2) / frame).clamp(2, FAN_IN as u64) as usize;
            if runs.len() <= fan_in {
                break;
            }
            // Merge adjacent chronological ranges in passes. Repeatedly merging
            // the first range with new runs would rewrite the same prefix.
            // The old vector remains allocated as input credits drop, and
            // the new vector starts empty before its output credits arrive.
            let outputs = runs.len().div_ceil(fan_in);
            let _handles = ctx.charge(
                runs.capacity()
                    .saturating_add(outputs)
                    .saturating_mul(size_of::<Run>()) as u64,
            )?;
            // The run list no longer grows by doubling. Return its growth
            // allowance only after admitting the full capacity above.
            for run in &mut runs {
                run._credit.resize(self.merge_run_bytes())?;
            }
            let mut old = std::mem::take(&mut runs).into_iter();
            runs.try_reserve_exact(outputs)
                .map_err(|_| ctx.memory_exceeded(u64::MAX))?;
            while old.len() > 1 {
                let group: Vec<_> = old.by_ref().take(fan_in).collect();
                runs.push(self.merge_group(
                    ctx,
                    group,
                    original,
                    fan_in,
                    self.merge_run_bytes(),
                )?);
            }
            runs.extend(old);
            self.passes += 1;
        }
        self.merge = Some(Merger::new(ctx, runs, &self.keys, self.columns.len())?);
        self.passes += 1;
        Ok(())
    }

    fn key_count(&self) -> usize {
        match &self.keys {
            Keys::Raw(c) => c.len(),
            Keys::Values { keys, .. } => keys.len(),
        }
    }

    /// The next sorted rows of the input's columns, at most `cap`.
    pub(super) fn next(&mut self, ctx: &Arc<Ctx>, cap: usize) -> Result<Option<Buffer>> {
        // On EOF or error the readers and file credits can drop immediately.
        let Some(mut merger) = self.merge.take() else {
            return Ok(None);
        };
        if merger.heap.is_empty() || self.remaining == 0 {
            return Ok(None);
        }
        // Merge directly into the admitted result. Hidden keys stay in the heads.
        let row = self.width as u64 * 8 + 8;
        let fit = usize::try_from(ctx.memory_room() / 4 / row).unwrap_or(usize::MAX);
        let cap = cap.min(fit.max(1)).min(self.remaining);
        let mut buffer = Buffer::new(ctx, &self.columns[..self.width], cap)?;
        let n = merger.next(ctx, &self.keys, &mut buffer.table.cols, cap)?;
        if n == 0 {
            return Ok(None);
        }
        buffer.table.len = n;
        buffer.reconcile()?;
        self.remaining -= n;
        if self.remaining != 0 && !merger.heap.is_empty() {
            self.merge = Some(merger);
        }
        Ok(Some(buffer))
    }
}

/// Raw (group slot, value...) tuples. Reuse the sorter's charged buffers,
/// file credits, encrypted frames and bounded merge fan-in. Equal tuples
/// need only one previous row, even across run and output frame boundaries.
pub(in crate::sparql) struct DistinctRows {
    sort: External,
    pending: Option<Buffer>,
    capacity: usize,
    _schema: OwnedCharge,
}

impl DistinctRows {
    pub(in crate::sparql) fn new(ctx: &Arc<Ctx>, width: usize) -> Result<Self> {
        let schema = OwnedCharge::new(ctx, size_of::<Self>() as u64 + 1024 + width as u64 * 64)?;
        let vars: Vec<_> = (0..width as VarId).collect();
        let node = Node::leaf(Kind::Sort(vars.clone()), vars.clone(), 1.0, String::new());
        let mut sort = External::new(ctx, &node, &vars).expect("spill enabled");
        sort.internal = true;
        sort.start(ctx);
        let capacity = (ctx.memory_room() / 16 / (width as u64 * 8)).clamp(1, 65536) as usize;
        Ok(Self {
            sort,
            pending: None,
            capacity,
            _schema: schema,
        })
    }

    pub(in crate::sparql) fn push(
        &mut self,
        ctx: &Arc<Ctx>,
        slot: u32,
        values: impl Iterator<Item = Id>,
    ) -> Result<()> {
        if self
            .pending
            .as_ref()
            .is_some_and(|b| b.table.len == self.capacity)
        {
            self.sort.write_run(ctx, self.pending.take().unwrap())?;
        }
        if self.pending.is_none() {
            self.pending = Some(Buffer::new(ctx, &self.sort.columns, self.capacity)?);
        }
        let t = &mut self.pending.as_mut().unwrap().table;
        t.cols[0].push(Id(u64::from(slot)));
        for (col, id) in t.cols[1..].iter_mut().zip(values) {
            col.push(id);
        }
        t.len += 1;
        Ok(())
    }

    pub(in crate::sparql) fn count(
        mut self,
        ctx: &Arc<Ctx>,
        counts: &mut [u64],
    ) -> Result<(u64, usize)> {
        let mut previous = Vec::<Id>::with_capacity(self.sort.width);
        let mut visit = |b: &Buffer| -> Result<()> {
            for row in 0..b.table.len {
                if row.is_multiple_of(1024) {
                    ctx.check()?;
                }
                let tuple = || b.table.cols.iter().map(|c| c[row]);
                if !previous.iter().copied().eq(tuple()) {
                    previous.clear();
                    previous.extend(tuple());
                    let count = counts.get_mut(previous[0].0 as usize).ok_or_else(|| {
                        crate::error::Error::Corrupt("distinct spill group".into())
                    })?;
                    *count = count
                        .checked_add(1)
                        .ok_or_else(|| crate::error::Error::invalid("COUNT overflow"))?;
                }
            }
            Ok(())
        };
        let Some(mut tail) = self.pending.take() else {
            return Ok((0, 0));
        };
        if !self.sort.spilled() {
            let _scratch = ctx.charge(External::raw_scratch_bytes(
                tail.charge.bytes(),
                tail.table.len,
            ))?;
            self.sort.sort_internal(ctx, &mut tail)?;
            visit(&tail)?;
            return Ok((0, 0));
        }
        self.sort.write_run(ctx, tail)?;
        self.sort.finish(ctx)?;
        while let Some(batch) = self.sort.next(ctx, self.capacity)? {
            visit(&batch)?;
        }
        Ok((self.sort.written, self.sort.passes))
    }
}

/// One run's place in the merge: its current frame and the frame's key values.
/// `_charge` is declared last so `reader`, `columns`, and `keys` all drop before credit.
struct Head {
    reader: SpillReader,
    columns: Vec<Vec<Id>>,
    keys: Vec<Vec<SortKey>>,
    at: usize,
    len: usize,
    _charge: Option<OwnedCharge>,
}

type HeadFrame = (Vec<Vec<Id>>, Vec<Vec<SortKey>>, usize, u64);

impl Head {
    /// Read the next frame, or return false at the end of the run.
    fn load(&mut self, ctx: &Arc<Ctx>, keys: &Keys) -> Result<bool> {
        // Free both outer and inner frame/key vectors before shrinking credit.
        self.keys = Vec::new();
        self.columns = Vec::new();
        self.len = 0;
        self.at = 0;
        // Retain persistent reader buffer credit across frame reloads.
        let reader_cap = self.reader.buffer_capacity();
        let mut charge = match self._charge.take() {
            Some(mut c) => {
                if c.bytes() > reader_cap {
                    c.resize(reader_cap)?;
                }
                c
            }
            None => OwnedCharge::new(ctx, reader_cap)?,
        };
        // Keep the persistent reader buffer credited even if `check()` or `next_frame_with`
        // fails before installing a new frame.
        let result = (|| -> Result<Option<HeadFrame>> {
            ctx.check()?;
            let Some((frame_cols, len)) = self
                .reader
                .next_frame_with(|need| charge.resize(need.max(charge.bytes())))?
            else {
                return Ok(None);
            };
            let step = ctx.reservation_step();
            let col_meta =
                (frame_cols.len() as u64).saturating_mul(std::mem::size_of::<Vec<Id>>() as u64);
            let mut bytes = self
                .reader
                .buffer_capacity()
                .saturating_add(col_meta)
                .saturating_add(
                    (frame_cols.len() as u64)
                        .saturating_mul(len as u64)
                        .saturating_mul(8),
                )
                .saturating_add(256);
            // `columns` is bound inside this closure AFTER `charge` so on any unwind
            // `columns` and `decoded` drop before `charge` is shrunk back to `reader_cap`.
            let mut columns = Some(frame_cols);
            let decoded = match keys {
                Keys::Raw(_) => Vec::new(),
                Keys::Values { keys, vars } => {
                    let keys_meta = (keys.len() as u64)
                        .saturating_mul(std::mem::size_of::<Vec<SortKey>>() as u64);
                    bytes = bytes.saturating_add(keys_meta);
                    charge.cover(bytes, step)?;
                    let mut decoded = Vec::with_capacity(keys.len());
                    for (key, _) in keys {
                        let slots_bytes = (len as u64).saturating_mul(size_of::<SortKey>() as u64);
                        bytes = bytes.saturating_add(slots_bytes);
                        let column: Vec<SortKey> = match key {
                            Key::Column(c) => {
                                if bytes > charge.bytes()
                                    && charge.resize(bytes.saturating_add(step)).is_err()
                                {
                                    charge.resize(bytes)?;
                                }
                                let mut col: Vec<SortKey> = Vec::with_capacity(len);
                                let col_ids = &columns.as_ref().expect("frame columns")[*c];
                                // Equal leading keys are adjacent in sorted runs. Reuse
                                // the preceding slot only for Arc-backed text, whose
                                // payload stays charged once until this frame drops.
                                let mut last_text = None;
                                for (row, &id) in col_ids.iter().enumerate() {
                                    if row.is_multiple_of(1024) {
                                        ctx.check()?;
                                    }
                                    if last_text == Some(id) {
                                        col.push(col[row - 1].clone());
                                        continue;
                                    }
                                    last_text = None;
                                    let value = match id.tag() {
                                        crate::id::Tag::Vocab => ctx
                                            .merge_vocab_value(id, |bound| {
                                                charge.cover(bytes.saturating_add(bound), step)
                                            })?,
                                        crate::id::Tag::Delta
                                        | crate::id::Tag::Local
                                        | crate::id::Tag::BNode => {
                                            ctx.decode_checked_with(id, false, |bound| {
                                                charge.cover(bytes.saturating_add(bound), step)
                                            })?
                                        }
                                        _ => ctx.value(id),
                                    };
                                    let text = value.as_ref().and_then(|v| v.text_heap_bytes());
                                    if text.is_some() {
                                        last_text = Some(id);
                                    }
                                    let sk = SortKey::new(value);
                                    bytes = bytes
                                        .saturating_add(text.unwrap_or_else(|| sk.payload_bytes()));
                                    charge.cover(bytes, step)?;
                                    // Keep a step for subsequent distinct keys. Release
                                    // unusually wide decode scratch without undoing
                                    // every stepped reservation on the very next row.
                                    let target = bytes.saturating_add(step);
                                    if charge.bytes() > target.saturating_add(step) {
                                        charge.resize(target)?;
                                    }
                                    col.push(sk);
                                }
                                col
                            }
                            Key::Expr { expr, exact } => {
                                // Admit the slots and return earlier scratch before
                                // the evaluator charges its map and temporary values.
                                charge.resize(bytes)?;
                                let key_step = if *exact { 0 } else { step };
                                let mut table = crate::sparql::table::Table::new(vars.clone());
                                table.cols = columns.take().expect("frame columns");
                                table.len = len;
                                let mut admit = |payload: u64,
                                                 expr_charge: &mut Option<
                                    crate::sparql::ctx::Charge<'_>,
                                >| {
                                    bytes = bytes.saturating_add(payload);
                                    if bytes > charge.bytes()
                                        && (key_step == 0
                                            || charge
                                                .resize_with(
                                                    bytes.saturating_add(key_step),
                                                    expr_charge,
                                                )
                                                .is_err())
                                    {
                                        charge.resize_with(bytes, expr_charge)?;
                                    }
                                    Ok(())
                                };
                                let evaluated =
                                    exec::spill_order_keys(ctx, &table, expr, &mut admit);
                                columns = Some(std::mem::take(&mut table.cols));
                                evaluated?
                            }
                        };
                        decoded.push(column);
                    }
                    decoded
                }
            };
            ctx.check()?;
            Ok(Some((columns.expect("frame columns"), decoded, len, bytes)))
        })();
        match result {
            Ok(Some((cols, decoded, len, bytes))) => {
                if charge.bytes() > bytes {
                    charge.resize(bytes)?;
                }
                self.columns = cols;
                self.keys = decoded;
                self.len = len;
                self.at = 0;
                self._charge = Some(charge);
                Ok(true)
            }
            Ok(None) => {
                // Free the reader's payload buffer before releasing its credit at EOF.
                self.reader.release_buffer();
                drop(charge);
                self._charge = None;
                Ok(false)
            }
            Err(err) => {
                // Frame columns and decoded keys have already dropped inside the closure;
                // shrink back to whatever reader buffer remains allocated and retain credit.
                let keep = self.reader.buffer_capacity();
                if charge.bytes() > keep {
                    let _ = charge.resize(keep);
                }
                self._charge = Some(charge);
                Err(err)
            }
        }
    }
}

/// A k-way merge of sorted runs. The heap holds the runs that have rows, ordered by
/// their current row and then by run, so that equal keys come from earlier runs first.
struct Merger {
    heads: Vec<Head>,
    heap: Vec<usize>,
    runs: Vec<Run>,
    _structure: OwnedCharge,
}

fn compare(keys: &Keys, a: &Head, b: &Head) -> Ordering {
    match keys {
        Keys::Raw(columns) => {
            for &c in columns {
                match a.columns[c][a.at].cmp(&b.columns[c][b.at]) {
                    Ordering::Equal => continue,
                    o => return o,
                }
            }
            Ordering::Equal
        }
        Keys::Values { keys, .. } => {
            for (k, &(_, asc)) in keys.iter().enumerate() {
                let o = a.keys[k][a.at].cmp(&b.keys[k][b.at]);
                let o = if asc { o } else { o.reverse() };
                if o != Ordering::Equal {
                    return o;
                }
            }
            Ordering::Equal
        }
    }
}

impl Merger {
    fn structure_bytes(n: usize) -> u64 {
        (n * (size_of::<Head>() + size_of::<usize>() + size_of::<Run>())) as u64
    }

    fn new(ctx: &Arc<Ctx>, runs: Vec<Run>, keys: &Keys, width: usize) -> Result<Self> {
        let structure = OwnedCharge::new(ctx, Self::structure_bytes(runs.len()))?;
        let mut merger = Merger {
            heads: Vec::with_capacity(runs.len()),
            heap: Vec::with_capacity(runs.len()),
            runs,
            _structure: structure,
        };
        merger.rewind(ctx, keys, width)?;
        Ok(merger)
    }

    fn rewind(&mut self, ctx: &Arc<Ctx>, keys: &Keys, width: usize) -> Result<()> {
        self.heads.clear();
        self.heap.clear();
        for run in &self.runs {
            let mut head = Head {
                reader: run.file.reader()?,
                columns: Vec::new(),
                keys: Vec::new(),
                at: 0,
                len: 0,
                _charge: None,
            };
            if head.load(ctx, keys)? {
                debug_assert_eq!(head.columns.len(), width);
                self.heap.push(self.heads.len());
            }
            self.heads.push(head);
        }
        for i in (0..self.heap.len() / 2).rev() {
            self.sift_down(keys, i);
        }
        Ok(())
    }

    /// When a short frame crosses an output buffer boundary, compare the
    /// two layouts over the entire stream. Retain just the unfinished
    /// suffix, then rewind the same admitted raw heads for the write.
    fn measure_frames(
        &mut self,
        ctx: &Arc<Ctx>,
        keys: &Keys,
        cols: &mut [Vec<Id>],
        writer: &mut SpillWriter,
        short: usize,
        cap: usize,
    ) -> Result<usize> {
        debug_assert!(matches!(keys, Keys::Raw(_)));
        let mut start = [0, 0];
        let mut bytes = [0u64; 2];
        let mut buffered = 0;
        while !self.heap.is_empty() {
            buffered += self.next(ctx, keys, cols, cap - buffered)?;
            for (i, limit) in [short, cap].into_iter().enumerate() {
                while start[i] < buffered && (buffered - start[i] >= limit || self.heap.is_empty())
                {
                    ctx.check()?;
                    let end = buffered.min(start[i] + limit);
                    bytes[i] = bytes[i].saturating_add(writer.frame_bytes(cols, start[i]..end));
                    start[i] = end;
                }
            }
            let done = start[0].min(start[1]);
            for col in &mut *cols {
                col.drain(..done);
            }
            buffered -= done;
            start[0] -= done;
            start[1] -= done;
        }
        self.rewind(ctx, keys, cols.len())?;
        Ok(if bytes[0] <= bytes[1] { short } else { cap })
    }

    fn write(
        &mut self,
        ctx: &Arc<Ctx>,
        keys: &Keys,
        cols: &mut [Vec<Id>],
        writer: &mut SpillWriter,
        short: usize,
        cap: usize,
    ) -> Result<()> {
        let compare = short < cap && matches!(keys, Keys::Raw(_));
        let crosses = compare
            && !cap.is_multiple_of(short)
            && self
                .runs
                .iter()
                .fold(0u64, |n, r| n.saturating_add(r.file.rows()))
                > cap as u64;
        let rows = if crosses {
            self.measure_frames(ctx, keys, cols, writer, short, cap)?
        } else {
            cap
        };
        while !self.heap.is_empty() {
            let n = self.next(ctx, keys, cols, rows)?;
            // Aligned layouts and single-buffer groups need no extra
            // read. Choose independently at each common boundary.
            let mut frame = rows;
            if compare && !crosses && n > short {
                let mut split = 0u64;
                for at in (0..n).step_by(short) {
                    ctx.check()?;
                    split = split.saturating_add(writer.frame_bytes(cols, at..n.min(at + short)));
                }
                if split <= writer.frame_bytes(cols, 0..n) {
                    frame = short;
                }
            }
            let part: Vec<_> = cols.iter().map(Vec::as_slice).collect();
            writer.set_frame_rows(frame);
            writer.write(&part, n)?;
            for col in &mut *cols {
                col.clear();
            }
        }
        Ok(())
    }

    fn less(&self, keys: &Keys, a: usize, b: usize) -> bool {
        match compare(keys, &self.heads[a], &self.heads[b]) {
            Ordering::Less => true,
            Ordering::Greater => false,
            Ordering::Equal => a < b,
        }
    }

    fn sift_down(&mut self, keys: &Keys, mut i: usize) {
        let n = self.heap.len();
        loop {
            let (l, r) = (2 * i + 1, 2 * i + 2);
            let mut least = i;
            if l < n && self.less(keys, self.heap[l], self.heap[least]) {
                least = l;
            }
            if r < n && self.less(keys, self.heap[r], self.heap[least]) {
                least = r;
            }
            if least == i {
                return;
            }
            self.heap.swap(i, least);
            i = least;
        }
    }

    /// Append the next rows, at most `cap`, to `out`, and return how many.
    fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        keys: &Keys,
        out: &mut [Vec<Id>],
        cap: usize,
    ) -> Result<usize> {
        let mut n = 0;
        while n < cap && !self.heap.is_empty() {
            if n.is_multiple_of(1024) {
                ctx.check()?;
            }
            let top = self.heap[0];
            if self.heap.len() == 1 {
                // The last run copies its frame without comparing.
                let head = &mut self.heads[top];
                let take = (head.len - head.at).min(cap - n);
                for (o, c) in out.iter_mut().zip(&head.columns) {
                    o.extend_from_slice(&c[head.at..head.at + take]);
                }
                head.at += take;
                n += take;
            } else {
                let head = &mut self.heads[top];
                for (o, c) in out.iter_mut().zip(&head.columns) {
                    o.push(c[head.at]);
                }
                head.at += 1;
                n += 1;
            }
            let head = &mut self.heads[top];
            if head.at == head.len && !head.load(ctx, keys)? {
                let last = self.heap.len() - 1;
                self.heap.swap(0, last);
                self.heap.pop();
            }
            if !self.heap.is_empty() {
                self.sift_down(keys, 0);
            }
        }
        Ok(n)
    }
}

/// Read the whole input of a blocking sort, spilling sorted runs when it outgrows its
/// share of memory. Returns the in-memory input when no run was written.
pub(super) fn load(
    ctx: &Arc<Ctx>,
    external: &mut External,
    child: &mut super::Operator,
    options: &super::CursorOptions,
) -> Result<Option<Buffer>> {
    let mut input = Buffer::new(ctx, &child.vars, 0)?;
    input.set_order(&child.order)?;
    external.start(ctx);
    while let Some(batch) = child.next(ctx, options, options.batch_rows)? {
        if external.full(ctx, &input, batch.table.len) {
            if !input.table.is_empty() {
                let full = std::mem::replace(&mut input, Buffer::new(ctx, &child.vars, 0)?);
                external.write_run(ctx, full)?;
            }
            if external.full(ctx, &input, batch.table.len) {
                // Keep the batch's existing credit and split it in write_run.
                external.write_run(ctx, batch)?;
                continue;
            }
        }
        if let Err(error) = merge::append(ctx, &mut input, &batch.table, 0..batch.table.len) {
            if !is_memory_refusal(&error) || ctx.check_memory_failure().is_err() {
                return Err(error);
            }
            let full = std::mem::replace(&mut input, Buffer::new(ctx, &child.vars, 0)?);
            external.write_run(ctx, full)?;
            external.write_run(ctx, batch)?;
        }
    }
    // A child or another query may have consumed room since the last append.
    if !external.spilled() && !external.full(ctx, &input, 0) {
        return Ok(Some(input));
    }
    external.write_run(ctx, input)?;
    external.finish(ctx)?;
    Ok(None)
}

#[cfg(test)]
mod head_reload_tests {
    use super::*;
    use crate::error::Error;
    use crate::spill::{Spill, SpillOptions};
    use crate::store::{Store, StoreOptions};

    fn sort_context(dir: &std::path::Path, encrypted: bool) -> (Arc<Spill>, Arc<Ctx>) {
        sort_context_with_limit(dir, encrypted, None)
    }

    fn sort_context_with_limit(
        dir: &std::path::Path,
        encrypted: bool,
        limit: Option<u64>,
    ) -> (Arc<Spill>, Arc<Ctx>) {
        let spill = Spill::open(&SpillOptions {
            dir: dir.to_path_buf(),
            max_bytes: 64 << 20,
            query_bytes: 64 << 20,
            min_free_bytes: 0,
            encrypted,
        })
        .unwrap();
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 128 << 10;
        ctx.spill = Some(Arc::new(spill.query(limit)));
        ctx.enable_cursor_accounting().unwrap();
        (spill, ctx.into_shared())
    }

    #[test]
    fn bounded_ingestion_keeps_ties_and_releases_cancelled_queries() {
        let dir = tempfile::tempdir().unwrap();
        // Both concurrent queries must be able to reserve their first
        // 64 MiB extent. Keep the per-query disk limit unchanged.
        let spill = Spill::open(&SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 128 << 20,
            query_bytes: 64 << 20,
            min_free_bytes: 0,
            encrypted: true,
        })
        .unwrap();
        std::thread::scope(|scope| {
            for cancel in [false, true] {
                let spill = &spill;
                scope.spawn(move || {
                    let store = Store::in_memory(StoreOptions::default());
                    let mut ctx = Ctx::new(store.snapshot());
                    ctx.mem_limit = 1 << 20;
                    ctx.spill = Some(Arc::new(spill.query(None)));
                    ctx.enable_cursor_accounting().unwrap();
                    let ctx = ctx.into_shared();
                    let vars = [ctx.var("k"), ctx.var("pos")];
                    let node = Node::leaf(
                        Kind::OrderBy {
                            keys: vec![(Expr::Var(vars[0]), true)],
                            limit: Some(91),
                        },
                        vars.to_vec(),
                        1.0,
                        String::new(),
                    );
                    let baseline = ctx.live_bytes();
                    let mut top = External::new(&ctx, &node, &vars).unwrap();
                    top.start(&ctx);
                    let mut distinct = DistinctRows::new(&ctx, 2).unwrap();
                    distinct.capacity = 2;
                    for i in 0..(LIVE_RUNS * 4) {
                        let mut batch = Buffer::new(&ctx, &vars, 1).unwrap();
                        batch.table.push_row(&[Id::bnode(0), Id::bnode(i as u64)]);
                        top.write_run(&ctx, batch).unwrap();
                        for j in 0..2 {
                            distinct
                                .push(&ctx, 0, std::iter::once(Id::bnode(((i + j) % 41) as u64)))
                                .unwrap();
                        }
                        assert!(top.runs.len() <= LIVE_RUNS);
                        assert!(distinct.sort.runs.len() <= LIVE_RUNS);
                    }
                    assert!(top.passes > 0 && distinct.sort.passes > 0);
                    let mut counts = [0];
                    if cancel {
                        ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                        assert!(top.compact(&ctx).is_err());
                        assert!(distinct.count(&ctx, &mut counts).is_err());
                    } else {
                        let (bytes, passes) = distinct.count(&ctx, &mut counts).unwrap();
                        assert_eq!(counts, [41]);
                        assert!(bytes > 0 && passes > 1);
                        top.finish(&ctx).unwrap();
                        let mut positions = Vec::new();
                        while let Some(batch) = top.next(&ctx, 15).unwrap() {
                            positions.extend_from_slice(&batch.table.cols[1]);
                        }
                        assert_eq!(positions, (0..91).map(Id::bnode).collect::<Vec<_>>());
                    }
                    drop(top);
                    assert_eq!(ctx.live_bytes(), baseline);
                });
            }
        });
        assert_eq!(spill.reserved_bytes(), 0);
    }

    #[test]
    fn internal_distinct_tuples_do_not_consume_produced_rows() {
        let dir = tempfile::tempdir().unwrap();
        let (spill, _) = sort_context(dir.path(), false);
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 256 << 10;
        ctx.max_rows_produced = 1;
        ctx.spill = Some(Arc::new(spill.query(None)));
        ctx.enable_cursor_accounting().unwrap();
        let ctx = ctx.into_shared();
        for n in [20, 4096] {
            let mut rows = DistinctRows::new(&ctx, 2).unwrap();
            for i in 0..n {
                rows.push(&ctx, 0, std::iter::once(Id::bnode(i % 13)))
                    .unwrap();
            }
            let mut counts = [0];
            let (bytes, _) = rows.count(&ctx, &mut counts).unwrap();
            assert_eq!(counts, [13]);
            assert_eq!(bytes > 0, n == 4096);
            assert_eq!(ctx.rows_produced(), 0);
            assert!(ctx.check_output_rows(2).is_err());
        }
        assert_eq!(spill.reserved_bytes(), 0);
    }

    #[test]
    fn group_reports_distinct_merges_on_its_only_output_page() {
        use super::super::{CursorOptions, FallbackPolicy, Operator};
        use crate::sparql::{plan::Agg, table::Table};
        let dir = tempfile::tempdir().unwrap();
        let (spill, ctx) = sort_context(dir.path(), false);
        let v = ctx.var("v");
        let count = ctx.var("count");
        let mut input = Table::new(vec![v]);
        for i in 0..4096 {
            input.push_row(&[Id::bnode(i % 123)]);
        }
        let values = Node::leaf(Kind::Values(input), vec![v], 4096.0, String::new());
        let mut node = Node::leaf(
            Kind::Group {
                keys: Vec::new(),
                aggs: vec![(
                    count,
                    Agg {
                        func: spargebra::algebra::AggregateFunction::Count,
                        expr: Some(Expr::Var(v)),
                        distinct: true,
                        fold: None,
                        registered: None,
                    },
                )],
            },
            vec![count],
            1.0,
            String::new(),
        );
        node.children.push(values);
        let mut root = Operator::build(&ctx, node, FallbackPolicy::RejectMaterialization).unwrap();
        let options = CursorOptions {
            batch_rows: 64,
            ..Default::default()
        };
        let batch = root.next(&ctx, &options, 1).unwrap().unwrap();
        assert_eq!(batch.table.cols[0], [Id::from_i64(123).unwrap()]);
        let counters = root.info.counters.as_ref().unwrap();
        let written = ctx.spill.as_ref().unwrap().written_bytes();
        assert!(written > 0);
        assert_eq!(counters["spilledBytes"], written);
        assert!(counters["spillPasses"].as_u64().unwrap() >= 2);
        assert!(root.next(&ctx, &options, 1).unwrap().is_none());
        assert_eq!(spill.reserved_bytes(), 0);
    }

    #[test]
    fn large_topk_truncates_only_the_final_merge() {
        use super::super::{CursorOptions, FallbackPolicy, Operator};
        use crate::sparql::table::Table;
        let dir = tempfile::tempdir().unwrap();
        let (spill, ctx) = sort_context(dir.path(), false);
        let v = ctx.var("v");
        let mut table = Table::new(vec![v]);
        for i in (1..=4096).rev() {
            table.push_row(&[Id::from_i64(i).unwrap()]);
        }
        let values = Node::leaf(Kind::Values(table), vec![v], 4096.0, String::new());
        let node = Node::unary(
            Kind::OrderBy {
                keys: vec![(Expr::Var(v), true)],
                limit: Some(1200),
            },
            values,
            String::new(),
        );
        assert!(!super::super::topk::eligible(&ctx, &node));
        let node = Node::unary(
            Kind::Slice {
                offset: 1100,
                limit: Some(100),
                whole: false,
            },
            node,
            String::new(),
        );
        let mut sort = Operator::build(&ctx, node, FallbackPolicy::RejectMaterialization).unwrap();
        let options = CursorOptions {
            batch_rows: 32,
            ..Default::default()
        };
        let mut ids = Vec::new();
        while let Some(batch) = sort.next(&ctx, &options, 31).unwrap() {
            ids.extend_from_slice(&batch.table.cols[0]);
        }
        assert_eq!(
            ids,
            (1101..=1200)
                .map(|i| Id::from_i64(i).unwrap())
                .collect::<Vec<_>>()
        );
        assert!(ctx.spill.as_ref().unwrap().files() > 1);
        drop(sort);
        assert_eq!(spill.reserved_bytes(), 0);
    }

    #[test]
    fn distinct_rows_deduplicate_across_frames_and_groups() {
        for encrypted in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (spill, ctx) = sort_context(dir.path(), encrypted);
            let start = ctx.live_bytes();
            let mut rows = DistinctRows::new(&ctx, 3).unwrap();
            for i in 0..8192 {
                rows.push(
                    &ctx,
                    (i % 2) as u32,
                    [Id::bnode(i % 999), Id::UNDEF].into_iter(),
                )
                .unwrap();
            }
            let mut counts = [0; 2];
            rows.count(&ctx, &mut counts).unwrap();
            assert_eq!(counts, [999, 999]);
            assert!(ctx.spill.as_ref().unwrap().files() > 1);
            assert_eq!(spill.reserved_bytes(), 0);
            assert_eq!(ctx.live_bytes(), start);
        }
    }

    #[test]
    fn small_sort_stays_in_memory_when_a_writer_cannot_fit() {
        use super::super::{CursorOptions, FallbackPolicy, Operator};
        use crate::sparql::table::Table;

        for (encrypted, batch_rows, room, order_by) in [
            (false, 2, 14_000, false),
            (true, 2, 14_000, false),
            (false, 1, 14_000, false),
            (true, 1, 14_000, false),
            (false, 1, 16_000, false),
            // A copied piece can fit beside the full writer even when
            // ORDER BY's decoded key and scratch cannot.
            (false, 1, 16_000, true),
            (true, 1, 16_000, true),
            (false, 1, 8_000, true),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (spill, ctx) = sort_context(dir.path(), encrypted);
            let vars = vec![ctx.var("v")];
            let mut table = Table::new(vars.clone());
            table.push_row(&[Id::bnode(2)]);
            table.push_row(&[Id::bnode(1)]);
            let values = Node::leaf(Kind::Values(table), vars.clone(), 2.0, String::new());
            let kind = if order_by {
                Kind::OrderBy {
                    keys: vec![(Expr::Var(vars[0]), true)],
                    limit: None,
                }
            } else {
                Kind::Sort(vars)
            };
            let node = Node::unary(kind, values, String::new());
            let baseline = ctx.live_bytes();
            let mut sort =
                Operator::build(&ctx, node, FallbackPolicy::RejectMaterialization).unwrap();
            let hold = ctx.charge(ctx.memory_room() - room).unwrap();
            let options = CursorOptions {
                batch_rows,
                ..Default::default()
            };
            let mut ids = Vec::new();
            while let Some(batch) = sort.next(&ctx, &options, 2).unwrap() {
                ids.extend_from_slice(&batch.table.cols[0]);
            }
            assert_eq!(ids, [Id::bnode(1), Id::bnode(2)]);
            assert_eq!(ctx.spill.as_ref().unwrap().files(), 0);
            assert_eq!(spill.reserved_bytes(), 0);
            drop(sort);
            drop(hold);
            assert_eq!(ctx.live_bytes(), baseline);
        }
    }

    #[test]
    fn first_spill_preserves_room_for_the_next_batch() {
        use super::super::{CursorOptions, FallbackPolicy, Operator};
        use crate::sparql::table::Table;

        for (rows, batch_rows, room, files) in [
            // The rounded 18-row buffer has an estimated peak of 8272.
            // At equality it becomes one short run at EOF.
            (18, 9, 16_544, 1),
            (18, 9, 16_546, 0),
            // The old first and second direct writes needed 25152 and
            // 25432 bytes. Neither should decide whether to spill.
            (18, 9, 25_151, 0),
            (18, 9, 25_152, 0),
            (18, 9, 25_200, 0),
            (18, 9, 25_431, 0),
            (18, 9, 25_432, 0),
            (18, 1, 25_200, 0),
            (18, 3, 25_200, 0),
            (18, 18, 25_200, 0),
            // Crossing 32 rows grows the buffer. The first run must fit
            // alongside both the rounded prefix and the pending batch.
            (19, 19, 27_472, 0),
            (32, 19, 27_472, 0),
            (33, 19, 27_472, 2),
            (38, 19, 27_271, 2),
            (38, 19, 27_272, 2),
            (38, 19, 27_472, 2),
            // The 32-row prefix merges with a 16-row run. At 96 rows
            // the next pass merges 48 and 32 rows before the final merge.
            (64, 16, 27_530, 4),
            (96, 16, 27_530, 8),
            // Fifteen initial runs need three intermediate passes.
            (256, 16, 27_530, 28),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (spill, ctx) = sort_context(dir.path(), false);
            let vars = ["key", "a", "b", "c"].map(|name| ctx.var(name)).to_vec();
            let top = u64::max(100, rows);
            let row = |key: u64| [key, 100 + key, top - key, key * 2].map(Id::bnode);
            let mut table = Table::new(vars.clone());
            for i in 0..rows {
                table.push_row(&row(1 + i * 17 % rows));
            }
            let key = vars[0];
            let values = Node::leaf(Kind::Values(table), vars, rows as f64, String::new());
            let node = Node::unary(Kind::Sort(vec![key]), values, String::new());
            let baseline = ctx.live_bytes();
            let mut sort =
                Operator::build(&ctx, node, FallbackPolicy::RejectMaterialization).unwrap();
            let hold = ctx.charge(ctx.memory_room() - room).unwrap();
            let before_pull = ctx.live_bytes();
            let options = CursorOptions {
                batch_rows,
                ..Default::default()
            };
            let mut seen = 0;
            while let Some(batch) = sort.next(&ctx, &options, options.batch_rows).unwrap() {
                for i in 0..batch.table.len {
                    seen += 1;
                    assert_eq!(batch.table.row(i), row(seen));
                }
            }
            assert_eq!(seen, rows);
            assert_eq!(
                ctx.spill.as_ref().unwrap().files(),
                files,
                "{rows} rows, batch {batch_rows}, room {room}"
            );
            assert_eq!(spill.reserved_bytes(), 0);
            if files > 0 {
                assert_eq!(ctx.live_bytes(), before_pull);
            }
            drop(sort);
            drop(hold);
            assert_eq!(ctx.live_bytes(), baseline);
        }
    }

    #[test]
    fn raw_merge_keeps_the_smaller_encoding_across_frame_boundaries() {
        use super::super::{CursorOptions, FallbackPolicy, Operator};
        use crate::sparql::table::Table;

        // Both layouts need two frames. Restarting the delta stream on
        // the value change is cheaper, whether it occurs at 40 or 64.
        for (zeros, plain_peak) in [(40, 728), (64, 736)] {
            for encrypted in [false, true] {
                let peak = plain_peak + if encrypted { 5 * 16 } else { 0 };
                for limit in [750, peak, peak - 1, 780] {
                    let dir = tempfile::tempdir().unwrap();
                    let (spill, ctx) = sort_context_with_limit(dir.path(), encrypted, Some(limit));
                    let vars = ["key", "a", "b", "c"].map(|name| ctx.var(name)).to_vec();
                    let mut table = Table::new(vars.clone());
                    let row = |i: usize| {
                        if i < zeros {
                            [Id::UNDEF; 4]
                        } else {
                            [Id::bnode(0x0001_0203_0405_0607); 4]
                        }
                    };
                    for i in 0..120 {
                        table.push_row(&row(i));
                    }
                    let key = vars[0];
                    let values = Node::leaf(Kind::Values(table), vars, 120.0, String::new());
                    let node = Node::unary(Kind::Sort(vec![key]), values, String::new());
                    let baseline = ctx.live_bytes();
                    let mut sort =
                        Operator::build(&ctx, node, FallbackPolicy::RejectMaterialization).unwrap();
                    let hold = ctx.charge(ctx.memory_room() - 40_000).unwrap();
                    let before = ctx.live_bytes();
                    let options = CursorOptions {
                        batch_rows: 40,
                        ..Default::default()
                    };
                    let query = ctx.spill.as_ref().unwrap();
                    if limit < peak {
                        assert!(matches!(
                            sort.next(&ctx, &options, 40),
                            Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Spill
                                && b.limit == limit && b.requested == peak
                        ));
                    } else {
                        let mut seen = 0;
                        while let Some(batch) = sort.next(&ctx, &options, 40).unwrap() {
                            for i in 0..batch.table.len {
                                assert_eq!(batch.table.row(i), row(seen));
                                seen += 1;
                            }
                        }
                        assert_eq!(seen, 120);
                        assert_eq!(query.written_bytes(), peak);
                        assert_eq!(ctx.live_bytes(), before);
                    }
                    assert_eq!(query.files(), 4);
                    assert_eq!(spill.reserved_bytes(), 0);
                    drop(sort);
                    drop(hold);
                    assert_eq!(ctx.live_bytes(), baseline);
                }
            }
        }
    }

    #[test]
    fn crossing_raw_frames_keep_ties_and_release_input_credit() {
        for fail_read in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (spill, ctx) = sort_context(dir.path(), false);
            let vars = ["key", "position", "a", "b"]
                .map(|name| ctx.var(name))
                .to_vec();
            let node = Node::leaf(Kind::Sort(vec![vars[0]]), vars.clone(), 1.0, String::new());
            let baseline = ctx.live_bytes();
            let mut sort = External::new(&ctx, &node, &vars).unwrap();
            sort.start(&ctx);
            for run in 0..9 {
                let mut batch = Buffer::new(&ctx, &vars, 40).unwrap();
                for i in 0..40 {
                    let pos = run * 40 + i;
                    batch
                        .table
                        .push_row(&[pos % 3, pos, 360 - pos, 2 * pos].map(Id::bnode));
                }
                sort.write_run(&ctx, batch).unwrap();
            }
            let hold = ctx.charge(ctx.memory_room() - 40_000).unwrap();
            if fail_read {
                // The first two reads load the original heads. A bad
                // frame during replay must abort the unfinished output.
                spill.inject_fault(crate::spill::Fault::Read, 3);
                assert!(matches!(sort.finish(&ctx), Err(Error::Corrupt(_))));
                assert_eq!(sort.query.files(), 10);
            } else {
                sort.finish(&ctx).unwrap();
                assert_eq!(sort.passes, 4);
                assert_eq!(sort.query.files(), 16);
                assert_eq!(sort.written, sort.query.written_bytes());
                let mut expected = (0..3).flat_map(|key| (key..360).step_by(3));
                while let Some(batch) = sort.next(&ctx, 7).unwrap() {
                    for i in 0..batch.table.len {
                        let pos = expected.next().unwrap();
                        assert_eq!(
                            batch.table.row(i),
                            [pos % 3, pos, 360 - pos, 2 * pos].map(Id::bnode)
                        );
                    }
                }
                assert_eq!(expected.next(), None);
            }
            assert_eq!(spill.reserved_bytes(), 0);
            drop(hold);
            assert_eq!(ctx.live_bytes(), baseline);
        }
    }

    #[test]
    fn compact_intermediate_frames_fit_the_spill_budget() {
        check_compact_merge(64, 550, 504, 596, 4);
    }

    #[test]
    fn compact_intermediate_frames_fit_the_spill_budget_across_passes() {
        check_compact_merge(96, 850, 752, 876, 8);
    }

    fn check_compact_merge(rows: usize, budget: u64, peak: u64, split: u64, files: u64) {
        use super::super::{CursorOptions, FallbackPolicy, Operator};
        use crate::sparql::table::Table;

        for (room, limit) in [
            (30_000, budget),
            (30_000, split),
            (30_000, peak),
            (30_000, peak - 1),
            // Under simultaneous pressure the second pass can read
            // compact inputs and revert to a shorter output writer.
            (27_530, peak),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let (spill, ctx) = sort_context_with_limit(dir.path(), false, Some(limit));
            let vars = ["key", "a", "b", "c"].map(|name| ctx.var(name)).to_vec();
            let mut table = Table::new(vars.clone());
            let row = [Id::UNDEF; 4];
            for _ in 0..rows {
                table.push_row(&row);
            }
            let key = vars[0];
            let values = Node::leaf(Kind::Values(table), vars, rows as f64, String::new());
            let node = Node::unary(Kind::Sort(vec![key]), values, String::new());
            let baseline = ctx.live_bytes();
            let mut sort =
                Operator::build(&ctx, node, FallbackPolicy::RejectMaterialization).unwrap();
            let hold = ctx.charge(ctx.memory_room() - room).unwrap();
            let before = ctx.live_bytes();
            let options = CursorOptions {
                batch_rows: 16,
                ..Default::default()
            };
            let query = ctx.spill.as_ref().unwrap();
            if limit < peak {
                // The first compact output cannot coexist with all inputs.
                assert!(matches!(
                    sort.next(&ctx, &options, 16),
                    Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Spill
                        && b.limit == limit && b.requested == peak
                ));
                assert_eq!(query.files(), (rows / 16) as u64);
            } else {
                let mut seen = 0;
                while let Some(batch) = sort.next(&ctx, &options, 16).unwrap() {
                    for i in 0..batch.table.len {
                        assert_eq!(batch.table.row(i), row);
                        seen += 1;
                    }
                }
                assert_eq!(seen, rows);
                assert_eq!(query.files(), files);
                assert_eq!(ctx.live_bytes(), before);
            }
            assert_eq!(spill.reserved_bytes(), 0);
            drop(sort);
            drop(hold);
            assert_eq!(ctx.live_bytes(), baseline);
        }
    }

    #[test]
    fn order_by_keeps_ties_across_the_buffered_prefix_and_next_batch() {
        use super::super::{CursorOptions, FallbackPolicy, Operator};
        use crate::sparql::table::Table;

        for encrypted in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (spill, ctx) = sort_context(dir.path(), encrypted);
            let vars = vec![ctx.var("key"), ctx.var("position")];
            let mut table = Table::new(vars.clone());
            for i in 0..38 {
                table.push_row(&[Id::bnode(i % 3), Id::bnode(i)]);
            }
            let kind = Kind::OrderBy {
                keys: vec![(Expr::Var(vars[0]), false)],
                limit: None,
            };
            let values = Node::leaf(Kind::Values(table), vars, 38.0, String::new());
            let node = Node::unary(kind, values, String::new());
            let baseline = ctx.live_bytes();
            let mut sort =
                Operator::build(&ctx, node, FallbackPolicy::RejectMaterialization).unwrap();
            let hold = ctx.charge(ctx.memory_room() - 20_000).unwrap();
            let options = CursorOptions {
                batch_rows: 19,
                ..Default::default()
            };
            let mut positions = Vec::new();
            while let Some(batch) = sort.next(&ctx, &options, 5).unwrap() {
                positions.extend_from_slice(&batch.table.cols[1]);
            }
            let expected: Vec<_> = (0..3)
                .rev()
                .flat_map(|key| (key..38).step_by(3))
                .map(Id::bnode)
                .collect();
            assert_eq!(positions, expected);
            assert_eq!(ctx.spill.as_ref().unwrap().files(), 2);
            assert_eq!(spill.reserved_bytes(), 0);
            drop(sort);
            drop(hold);
            assert_eq!(ctx.live_bytes(), baseline);
        }
    }

    #[test]
    fn intermediate_frames_keep_ties_across_passes() {
        for encrypted in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let (spill, ctx) = sort_context(dir.path(), encrypted);
            let vars = vec![ctx.var("key"), ctx.var("position")];
            let kind = Kind::OrderBy {
                keys: vec![(Expr::Var(vars[0]), true)],
                limit: None,
            };
            let node = Node::leaf(kind, vars.clone(), 1.0, String::new());
            let baseline = ctx.live_bytes();
            let mut sort = External::new(&ctx, &node, &vars).unwrap();
            sort.start(&ctx);
            for run in 0..9 {
                let mut batch = Buffer::new(&ctx, &vars, 16).unwrap();
                for i in 0..16 {
                    let pos = run * 16 + i;
                    batch.table.push_row(&[Id::bnode(pos % 3), Id::bnode(pos)]);
                }
                sort.write_run(&ctx, batch).unwrap();
            }
            // Force pairs and carry the ninth run through three passes.
            let hold = ctx.charge(ctx.memory_room() - 36_000).unwrap();
            sort.finish(&ctx).unwrap();
            assert_eq!(sort.passes, 4);
            assert_eq!(sort.query.files(), 16);
            assert_eq!(sort.written, sort.query.written_bytes());
            let first = &sort.merge.as_ref().unwrap().runs[0].file;
            assert_eq!(first.rows(), 128);
            assert_eq!(first.max_frame_rows(), 16);
            assert_eq!(first.frames(), 8);
            let mut positions = Vec::new();
            while let Some(batch) = sort.next(&ctx, 7).unwrap() {
                positions.extend_from_slice(&batch.table.cols[1]);
            }
            let expected: Vec<_> = (0..3)
                .flat_map(|key| (key..144).step_by(3))
                .map(Id::bnode)
                .collect();
            assert_eq!(positions, expected);
            assert_eq!(spill.reserved_bytes(), 0);
            drop(hold);
            assert_eq!(ctx.live_bytes(), baseline);
        }
    }

    #[test]
    fn intermediate_refusal_releases_completed_groups_and_inputs() {
        let dir = tempfile::tempdir().unwrap();
        let (spill, ctx) = sort_context(dir.path(), false);
        let vars = ["key", "a", "b", "c"].map(|name| ctx.var(name)).to_vec();
        let node = Node::leaf(Kind::Sort(vec![vars[0]]), vars.clone(), 1.0, String::new());
        let baseline = ctx.live_bytes();
        let mut sort = External::new(&ctx, &node, &vars).unwrap();
        sort.start(&ctx);
        for rows in [8, 8, 64, 64] {
            let mut batch = Buffer::new(&ctx, &vars, rows).unwrap();
            for i in 0..rows {
                batch.table.push_row(&[Id::bnode(i as u64); 4]);
            }
            sort.write_run(&ctx, batch).unwrap();
        }
        // The first pair fits. The second needs full frames and cannot
        // load its heads alongside the writer and output table.
        let hold = ctx.charge(ctx.memory_room() - 26_000).unwrap();
        assert!(matches!(
            sort.finish(&ctx),
            Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory
        ));
        assert_eq!(sort.query.files(), 5);
        assert_eq!(spill.reserved_bytes(), 0);
        drop(hold);
        assert_eq!(ctx.live_bytes(), baseline);
    }

    #[test]
    fn piece_writer_needs_the_sorted_piece_but_no_sort_scratch() {
        for encrypted in [false, true] {
            for rows in [1, 63, 64, 65] {
                let dir = tempfile::tempdir().unwrap();
                let (spill, ctx) = sort_context(dir.path(), encrypted);
                let vars = vec![ctx.var("v")];
                let node = Node::leaf(Kind::Sort(vars.clone()), vars.clone(), 1.0, String::new());
                let baseline = ctx.live_bytes();
                let mut sort = External::new(&ctx, &node, &vars).unwrap();
                sort.start(&ctx);
                let mut batch = Buffer::new(&ctx, &vars, rows).unwrap();
                for i in (0..rows).rev() {
                    batch.table.push_row(&[Id::bnode(i as u64)]);
                }
                batch.reconcile().unwrap();
                // The sorted copy also owns one order variable.
                let need = sort.query.frame_writer_bytes(1, rows.min(sort.frame_rows))
                    + 2 * size_of::<&[Id]>() as u64
                    + sort.run_bytes()
                    + batch.charge.bytes()
                    + size_of::<VarId>() as u64;
                let hold = ctx.charge(ctx.memory_room() - (need - 1)).unwrap();
                let before = ctx.live_bytes();
                assert!(matches!(
                    sort.sort_piece(&ctx, &batch.table, 0..rows, &mut Report::default()),
                    Err(Error::BudgetExceeded(_))
                ));
                assert_eq!(ctx.live_bytes(), before);
                assert_eq!(sort.query.files(), 0);
                assert_eq!(spill.reserved_bytes(), 0);
                hold.resize(hold.bytes() - 1).unwrap();
                sort.write_run(&ctx, batch).unwrap();
                assert_eq!(sort.query.files(), 1);
                assert_eq!(ctx.live_bytes(), baseline + hold.bytes() + sort.run_bytes());
                drop(sort);
                drop(hold);
                assert_eq!(ctx.live_bytes(), baseline);
                assert_eq!(spill.reserved_bytes(), 0);
            }
        }
    }

    #[test]
    fn sort_writer_admission_covers_codec_and_each_live_file_key() {
        let mut plain = None;
        for encrypted in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let spill = Spill::open(&SpillOptions {
                dir: dir.path().to_path_buf(),
                max_bytes: 64 << 20,
                query_bytes: 64 << 20,
                min_free_bytes: 0,
                encrypted,
            })
            .unwrap();
            let store = Store::in_memory(StoreOptions::default());
            let mut ctx = Ctx::new(store.snapshot());
            ctx.mem_limit = 128 << 10;
            ctx.spill = Some(Arc::new(spill.query(None)));
            ctx.enable_cursor_accounting().unwrap();
            let ctx = ctx.into_shared();
            let vars = vec![ctx.var("v")];
            let node = Node::leaf(Kind::Sort(vars.clone()), vars.clone(), 1.0, String::new());
            let baseline = ctx.live_bytes();
            let mut sort = External::new(&ctx, &node, &vars).unwrap();
            sort.start(&ctx);
            assert_eq!(sort.frame_rows, 64);
            let batch = || {
                let mut batch = Buffer::new(&ctx, &vars, 64).unwrap();
                for i in 0..64 {
                    batch
                        .table
                        .push_row(&[Id::new(crate::id::Tag::Vocab, i * 123_457)]);
                }
                batch
            };

            // The old 8512-byte writer allowance fits here alongside the raw sort.
            // The LZ4 table alone takes 8192 bytes, before any frame buffers.
            let input = batch();
            let hold = ctx.charge(ctx.memory_room() - 14_000).unwrap();
            assert!(matches!(
                sort.write_run(&ctx, input),
                Err(Error::BudgetExceeded(_))
            ));
            assert_eq!(sort.query.files(), 0);
            drop(hold);
            assert_eq!(ctx.live_bytes(), baseline);

            sort.write_run(&ctx, batch()).unwrap();
            let per_run = ctx.live_bytes() - baseline;
            if let Some(plain) = plain {
                assert!(per_run >= plain + 584, "each AES-GCM context stays live");
                let hold = ctx.charge(ctx.memory_room() - plain).unwrap();
                assert!(matches!(
                    OwnedCharge::new(&ctx, sort.run_bytes()),
                    Err(Error::BudgetExceeded(_))
                ));
                drop(hold);
                assert_eq!(ctx.live_bytes(), baseline + per_run);
            } else {
                plain = Some(per_run);
            }
            for n in 2..=4 {
                sort.write_run(&ctx, batch()).unwrap();
                assert_eq!(ctx.live_bytes(), baseline + n * per_run);
            }
            sort.finish(&ctx).unwrap();
            let mut rows = 0;
            while let Some(batch) = sort.next(&ctx, 64).unwrap() {
                rows += batch.table.len;
            }
            assert_eq!(rows, 4 * 64);
            assert_eq!(ctx.live_bytes(), baseline);
            assert_eq!(spill.reserved_bytes(), 0);
        }
    }

    #[test]
    fn raw_head_refuses_wide_frame_before_allocating() {
        const ROWS: usize = 1024;
        const WIDTH: usize = 24;
        let dir = tempfile::tempdir().unwrap();
        let spill = Spill::open(&SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 64 << 20,
            query_bytes: 64 << 20,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let qspill = Arc::new(spill.query(None));
        let mut writer = qspill.create(SpillKind::SortRun, WIDTH).unwrap();
        writer.set_frame_rows(ROWS);
        let ids: Vec<Id> = (0..ROWS as u64)
            .map(|i| {
                Id::new(
                    crate::id::Tag::Vocab,
                    i.wrapping_mul(0x9e37_79b9) & 0xffff_ffff,
                )
            })
            .collect();
        writer.write(&[ids.as_slice(); WIDTH], ROWS).unwrap();
        let run = Arc::new(writer.finish().unwrap());
        let mut head = Head {
            reader: run.reader().unwrap(),
            columns: Vec::new(),
            keys: Vec::new(),
            at: 0,
            len: 0,
            _charge: None,
        };

        let store = Store::in_memory(StoreOptions::default());
        let mut target = Ctx::new(store.snapshot());
        target.mem_limit = 512 * 1024;
        target.enable_cursor_accounting().unwrap();
        let target = target.into_shared();
        let hold = target.charge(target.mem_limit - 4096).unwrap();
        let baseline = target.live_bytes();
        let keys = Keys::Raw(vec![0]);
        let mut result = None;
        let peak = crate::test_alloc::record_peak_live(|| {
            result = Some(head.load(&target, &keys));
        });
        assert!(matches!(
            result.unwrap(),
            Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory
        ));
        assert_eq!(head.reader.buffer_capacity(), 0);
        assert_eq!(target.live_bytes(), baseline);
        assert!(
            peak < ROWS * 8,
            "frame allocated {peak} bytes before refusal"
        );
        drop(hold);
        assert!(head.load(&target, &keys).unwrap(), "same frame fits");
        assert_eq!(head.len, ROWS);
        assert_eq!(head.columns.len(), WIDTH);
        assert_eq!(head.columns[0], ids);
        assert!(head.reader.buffer_capacity() > 0);
        assert!(!head.load(&target, &keys).unwrap());
        assert_eq!(target.live_bytes(), 0);
    }

    #[test]
    fn blank_node_merge_keys_require_decode_credit_before_allocation() {
        let dir = tempfile::tempdir().unwrap();
        let (_spill, ctx) = sort_context(dir.path(), false);
        let mut writer = ctx
            .spill
            .as_ref()
            .unwrap()
            .create(SpillKind::SortRun, 1)
            .unwrap();
        let rows = [Id::bnode(7); 64];
        writer.set_frame_rows(rows.len());
        for _ in 0..2 {
            writer.write(&[&rows], rows.len()).unwrap();
        }
        let run = Arc::new(writer.finish().unwrap());
        let mut head = Head {
            reader: run.reader().unwrap(),
            columns: Vec::new(),
            keys: Vec::new(),
            at: 0,
            len: 0,
            _charge: None,
        };
        let keys = Keys::Values {
            keys: vec![(Key::Column(0), true)],
            vars: vec![0],
        };
        assert!(head.load(&ctx, &keys).unwrap());
        // Only the final shared payload fits on reload. The checked decoder
        // must first reserve the larger bound for constructing the label.
        let hold = ctx.charge(ctx.memory_remaining()).unwrap();
        assert!(
            matches!(head.load(&ctx, &keys), Err(Error::BudgetExceeded(b)) if b.kind == crate::BudgetKind::Memory)
        );
        drop(hold);
        assert_eq!(ctx.live_bytes(), head.reader.buffer_capacity());
    }

    #[test]
    fn repeated_text_in_a_merge_frame_retains_one_payload_per_run_of_equal_ids() {
        let dir = tempfile::tempdir().unwrap();
        let (_spill, ctx) = sort_context(dir.path(), false);
        let mut writer = ctx
            .spill
            .as_ref()
            .unwrap()
            .create(SpillKind::SortRun, 1)
            .unwrap();
        let key = |c: &str| {
            ctx.intern_term(&oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(
                c.repeat(4096),
            )))
        };
        let (a, b) = (key("a"), key("b"));
        let rows = [a; 64];
        let mut mixed = rows;
        mixed[32..].fill(b);
        writer.set_frame_rows(64);
        writer.write(&[&rows], rows.len()).unwrap();
        writer.write(&[&mixed], mixed.len()).unwrap();
        let run = Arc::new(writer.finish().unwrap());
        let mut head = Head {
            reader: run.reader().unwrap(),
            columns: Vec::new(),
            keys: Vec::new(),
            at: 0,
            len: 0,
            _charge: None,
        };
        let keys = Keys::Values {
            keys: vec![(Key::Column(0), true)],
            vars: vec![0],
        };
        let baseline = ctx.live_bytes();
        for (ids, payloads) in [(rows, 1), (mixed, 2)] {
            assert!(head.load(&ctx, &keys).unwrap());
            assert_eq!(head.columns[0], ids);
            let charge = head._charge.as_ref().unwrap().bytes() - head.reader.buffer_capacity();
            let fixed =
                256 + 2 * size_of::<Vec<Id>>() + 64 * (size_of::<Id>() + size_of::<SortKey>());
            assert_eq!(
                charge as usize,
                fixed + payloads * (4096 + 2 * size_of::<usize>())
            );
            let order = head.keys[0][31].cmp(&head.keys[0][32]);
            assert_eq!(
                order,
                if payloads == 1 {
                    Ordering::Equal
                } else {
                    Ordering::Less
                }
            );
        }
        assert!(!head.load(&ctx, &keys).unwrap());
        assert_eq!(ctx.live_bytes(), baseline);
    }

    #[test]
    fn merge_releases_vocab_scratch_before_an_expression_charges_its_map() {
        use crate::io::{RdfFormat, Source};
        use crate::sparql::value::Value;

        let store = Store::in_memory(StoreOptions::default());
        let text = "x".repeat(4096);
        store
            .load_base(&[Source::from_bytes(
                format!("<urn:s> <urn:p> \"{text}\" .\n").into_bytes(),
                RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let snap = store.snapshot();
        let id = snap
            .lookup_term(&oxrdf::Literal::new_simple_literal(&text).into())
            .unwrap();
        assert_eq!(id.tag(), crate::id::Tag::Vocab);
        let mut ctx = Ctx::new(snap);
        ctx.mem_limit = 2 << 20;
        ctx.enable_cursor_accounting().unwrap();
        let ctx = ctx.into_shared();
        let v = ctx.var("v");
        let keys = Keys::Values {
            keys: vec![
                (Key::Column(0), true),
                (Key::expression(Expr::Bound(v)), true),
            ],
            vars: vec![v],
        };

        let dir = tempfile::tempdir().unwrap();
        let spill = Spill::open(&SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 64 << 20,
            query_bytes: 64 << 20,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let query = Arc::new(spill.query(None));
        let mut writer = query.create(SpillKind::SortRun, 1).unwrap();
        writer.write(&[&[id]], 1).unwrap();
        let run = Arc::new(writer.finish().unwrap());
        // Leave exactly the reader admission and two steps. The first step
        // admits key metadata, and reconstructing the literal takes the second.
        // BOUND then needs its own map while only the text and slots remain.
        let mut frame = 0;
        run.reader()
            .unwrap()
            .next_frame_with(|need| {
                frame = need;
                Ok(())
            })
            .unwrap()
            .unwrap();
        let room = frame + 2 * ctx.reservation_step();
        let _hold = ctx.charge(ctx.memory_room() - room).unwrap();
        let baseline = ctx.live_bytes();
        let mut head = Head {
            reader: run.reader().unwrap(),
            columns: Vec::new(),
            keys: Vec::new(),
            at: 0,
            len: 0,
            _charge: None,
        };
        assert!(head.load(&ctx, &keys).unwrap());
        assert_eq!(head.columns[0], [id]);
        let bound = SortKey::new(Some(Value::Bool(true)));
        assert_eq!(head.keys[1][0].cmp(&bound), Ordering::Equal);
        assert!(!head.load(&ctx, &keys).unwrap());
        assert_eq!(ctx.live_bytes(), baseline);
    }

    #[test]
    fn head_load_retains_reader_credit_across_reloads_refuses_before_decode_and_releases_at_eof() {
        let dir = tempfile::tempdir().unwrap();
        let spill = Spill::open(&SpillOptions {
            dir: dir.path().to_path_buf(),
            max_bytes: 64 << 20,
            query_bytes: 64 << 20,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();

        let store = Store::in_memory(StoreOptions::default());
        let pad = "z".repeat(4096);
        let mut ttl = String::from("@prefix ex: <http://example.org/> .\n");
        for i in 0..8 {
            ttl.push_str(&format!(
                "ex:s{i} ex:small \"s{i}\" ; ex:big \"b{i}-{pad}\" .\n"
            ));
        }
        store
            .load(&[crate::io::Source::from_bytes(
                ttl.into_bytes(),
                crate::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        store.compact().unwrap();
        let snap = store.snapshot();
        let small_ids: Vec<Id> = (0..8)
            .map(|i| {
                snap.lookup_term(&oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(
                    format!("s{i}"),
                )))
                .unwrap()
            })
            .collect();
        let big_ids: Vec<Id> = (0..8)
            .map(|i| {
                snap.lookup_term(&oxrdf::Term::Literal(oxrdf::Literal::new_simple_literal(
                    format!("b{i}-{pad}"),
                )))
                .unwrap()
            })
            .collect();

        // Write one SpillRun containing two frames: frame 1 has short literals, frame 2
        // has 8 × 4 KiB literals.
        let qspill = Arc::new(spill.query(None));
        let mut writer = qspill.create(SpillKind::SortRun, 1).unwrap();
        writer.set_frame_rows(8);
        writer.write(&[small_ids.as_slice()], 8).unwrap();
        writer.write(&[big_ids.as_slice()], 8).unwrap();
        let run = Arc::new(writer.finish().unwrap());

        let mut ctx = Ctx::new(snap);
        ctx.mem_limit = 512 * 1024;
        ctx.enable_cursor_accounting().unwrap();
        let ctx = ctx.into_shared();
        let keys = Keys::Values {
            keys: vec![(Key::Column(0), true)],
            vars: vec![0],
        };

        let mut head = Head {
            reader: run.reader().unwrap(),
            columns: Vec::new(),
            keys: Vec::new(),
            at: 0,
            len: 0,
            _charge: None,
        };
        assert!(head.load(&ctx, &keys).unwrap(), "frame 1 loads");
        assert_eq!(head.len, 8);
        let live_after_f1 = ctx.live_bytes();
        assert!(live_after_f1 > 0, "frame 1 holds live credit");

        // Hold almost all remaining budget so frame 1 releases cleanly during reload,
        // while frame 2's 8 × 4 KiB literals exceed the budget during Head::load.
        let room = ctx.memory_remaining();
        let hold = ctx.charge(room.saturating_sub(4096)).unwrap();
        let err = head
            .load(&ctx, &keys)
            .expect_err("frame 2 must refuse under tight budget");
        assert!(
            matches!(
                err,
                Error::BudgetExceeded(b)
                    if matches!(b.kind, crate::BudgetKind::Memory | crate::BudgetKind::ServerMemory)
            ),
            "expected Memory BudgetExceeded on frame 2 reload, got {err:?}"
        );
        assert_eq!(head.len, 0);
        assert!(head.columns.is_empty() && head.keys.is_empty());
        assert_eq!(
            head._charge.as_ref().map_or(0, OwnedCharge::bytes),
            head.reader.buffer_capacity(),
            "after refusal only persistent reader buffer credit remains"
        );
        drop(hold);

        // Fresh reader: load both frames cleanly, then hit EOF and verify reader buffer
        // and all live credit are released back to 0.
        let mut head_ok = Head {
            reader: run.reader().unwrap(),
            columns: Vec::new(),
            keys: Vec::new(),
            at: 0,
            len: 0,
            _charge: None,
        };
        assert!(head_ok.load(&ctx, &keys).unwrap(), "frame 1 loads");
        assert!(head_ok.load(&ctx, &keys).unwrap(), "frame 2 loads");
        let charged_before_eof = head_ok._charge.as_ref().map_or(0, OwnedCharge::bytes);
        let live_before_eof = ctx.live_bytes();
        assert!(charged_before_eof > 0, "frame 2 holds live credit");
        assert!(!head_ok.load(&ctx, &keys).unwrap(), "EOF returns false");
        assert_eq!(
            head_ok.reader.buffer_capacity(),
            0,
            "EOF must release reader payload buffer"
        );
        assert!(head_ok._charge.is_none());
        let live_after_eof = ctx.live_bytes();
        assert_eq!(
            live_before_eof - live_after_eof,
            charged_before_eof,
            "EOF must release exactly Head's entire live credit (reader + frame + keys)"
        );
        drop(head);
        drop(head_ok);
        ctx.release_work();
    }
}

#[cfg(test)]
#[test]
fn spill_merge_head_admits_wide_order_keys_incrementally() {
    use crate::sparql::expr::ArithOp;
    use crate::sparql::value::Value;
    use crate::spill::{Spill, SpillOptions};

    let dir = tempfile::tempdir().unwrap();
    let spill = Spill::open(&SpillOptions {
        dir: dir.path().to_path_buf(),
        max_bytes: 1 << 30,
        query_bytes: 1 << 30,
        min_free_bytes: 0,
        encrypted: false,
    })
    .unwrap();
    let store = crate::store::Store::in_memory(Default::default());
    let mut ctx = Ctx::new(store.snapshot());
    ctx.mem_limit = 768 << 10;
    let var = ctx.var("value");
    let ctx = Arc::new(ctx);
    ctx.attach_owner();

    let mut writer = Arc::new(spill.query(None))
        .create(SpillKind::SortRun, 1)
        .unwrap();
    let rows = vec![Id::from_i64(2).unwrap(); 1024];
    writer.write(&[&rows], rows.len()).unwrap();
    let run = Arc::new(writer.finish().unwrap());
    let factor = Value::from_typed(&"9".repeat(4000), oxrdf::vocab::xsd::INTEGER.as_str());
    let expr = Expr::Arith(
        Box::new(Expr::Var(var)),
        Box::new(Expr::Lit(Id::UNDEF, factor)),
        ArithOp::Mul,
    );
    let keys = Keys::Values {
        keys: vec![(Key::expression(expr), true)],
        vars: vec![var],
    };
    assert!(matches!(
        Merger::new(
            &ctx,
            vec![Run {
                depth: 0,
                file: run,
                _credit: OwnedCharge::new(&ctx, 0).unwrap()
            }],
            &keys,
            1
        ),
        Err(crate::error::Error::BudgetExceeded(_))
    ));
    assert!(ctx.mem_peak() >= 640 << 10, "peak {}", ctx.mem_peak());
    assert_eq!(ctx.live_bytes(), 0);
    assert_eq!(spill.reserved_bytes(), 0);
}

#[cfg(all(test, feature = "geo"))]
#[test]
fn spill_merge_keeps_credit_between_rows_of_geometry_key() {
    assert_spill_merge_keeps_geometry_key(false);
}

#[cfg(all(test, feature = "geo"))]
#[test]
fn spill_merge_releases_column_slack_before_geometry_key() {
    assert_spill_merge_keeps_geometry_key(true);
}

#[cfg(all(test, feature = "geo"))]
fn assert_spill_merge_keeps_geometry_key(column_key: bool) {
    use crate::geo::{WKT_LITERAL, memo::GeoMemo};
    use crate::sparql::{expr::Func, value::Value};
    use crate::spill::{Spill, SpillOptions};
    use spargebra::algebra::Function;

    let dir = tempfile::tempdir().unwrap();
    let spill = Spill::open(&SpillOptions {
        dir: dir.path().to_path_buf(),
        max_bytes: 1 << 30,
        query_bytes: 1 << 30,
        min_free_bytes: 0,
        encrypted: false,
    })
    .unwrap();
    let query = Arc::new(spill.query(None));
    let store = crate::store::Store::in_memory(Default::default());
    let mut ctx = Ctx::new(store.snapshot());
    ctx.geo = GeoMemo::with_budget(0);
    let row = ctx.var("row");
    let column = ctx.var("column");
    let first = Id::from_i64(1).unwrap();
    let geometry_row = Id::from_i64(2).unwrap();
    let competing = Id::from_i64(3).unwrap();
    let blank = Id::bnode(42);
    let write_run = |rows: &[Id], values: &[Id]| {
        let mut writer = query.create(SpillKind::SortRun, 2).unwrap();
        writer.write(&[rows, values], rows.len()).unwrap();
        Arc::new(writer.finish().unwrap())
    };
    let runs = vec![
        write_run(&[competing], &[blank]),
        write_run(&[first, geometry_row], &[Id::UNDEF, blank]),
    ];

    let wkt = format!("LINESTRING({}0 0)", "0 0, 1 1, ".repeat(7000));
    let geometry = crate::geo::parse(&wkt, WKT_LITERAL).unwrap();
    let geometry_bytes = crate::geo::to_wkt(&geometry).len() as u64 + 64;
    let literal =
        oxrdf::Literal::new_typed_literal(wkt, oxrdf::NamedNodeRef::new_unchecked(WKT_LITERAL));
    let id = ctx.intern_term(&oxrdf::Term::Literal(literal.clone()));
    let as_wkt = Expr::Call(
        Func::Ext(format!("{}asWKT", crate::geo::vocab::GEOF)),
        vec![Expr::Lit(id, Value::from_literal(&literal))],
    );
    let length = Expr::Call(
        Func::Builtin(Function::StrLen),
        vec![Expr::Call(Func::Builtin(Function::Str), vec![as_wkt])],
    );
    let is_row = |id| {
        Box::new(Expr::SameTerm(
            Box::new(Expr::Var(row)),
            Box::new(Expr::Const(id)),
        ))
    };
    let zero = Expr::Const(Id::from_i64(0).unwrap());
    let mut keys = Vec::new();
    let (other_rows, payload) = if column_key {
        keys.push((Key::Column(1), true));
        (zero, 2 * SortKey::new(ctx.value(blank)).payload_bytes())
    } else {
        let text = Value::Str("x".repeat(20_000).into());
        let payload = SortKey::new(Some(text.clone())).payload_bytes();
        (
            Expr::If(
                is_row(first),
                Box::new(Expr::Lit(Id::UNDEF, text)),
                Box::new(zero),
            ),
            payload,
        )
    };
    let expr = Expr::If(is_row(geometry_row), Box::new(length), Box::new(other_rows));
    keys.push((Key::expression(expr), true));
    let reader_bytes: u64 = runs
        .iter()
        .map(|run| {
            let mut reader = run.reader().unwrap();
            assert!(reader.next_frame().unwrap().is_some());
            reader.buffer_capacity()
        })
        .sum();
    let vec_meta = 2 * (2 * size_of::<Vec<Id>>() + keys.len() * size_of::<Vec<SortKey>>()) as u64;
    let frame_bytes = reader_bytes
        + vec_meta
        + 2 * 256
        + 3 * (2 * 8 + (keys.len() * size_of::<SortKey>()) as u64);
    let keys = Keys::Values {
        keys,
        vars: vec![row, column],
    };
    let evaluator = ctx.nvars() as u64 * 16 + 128;
    let setup = ctx.live_bytes();
    // The first head is already live when the second head evaluates its WKT.
    ctx.mem_limit =
        setup + frame_bytes + evaluator + payload + geometry_bytes + Merger::structure_bytes(2);
    assert!(ctx.reservation_step() < geometry_bytes);
    let ctx = ctx.into_shared();
    let runs = runs
        .into_iter()
        .map(|file| Run {
            depth: 0,
            file,
            _credit: OwnedCharge::new(&ctx, 0).unwrap(),
        })
        .collect();
    let mut merge = Merger::new(&ctx, runs, &keys, 2).unwrap();
    let mut out = [Vec::new(), Vec::new()];
    assert_eq!(merge.next(&ctx, &keys, &mut out, 3).unwrap(), 3);
    assert_eq!(out[0], [first, competing, geometry_row]);
    drop(merge);
    assert_eq!(ctx.live_bytes(), setup + geometry_bytes);
}

#[test]
fn wide_runs_keep_stable_ties_and_refuse_unaffordable_merge_scratch() {
    use crate::spill::{Spill, SpillOptions};
    use crate::store::Store;
    let dir = tempfile::tempdir().unwrap();
    let spill = Spill::open(&SpillOptions {
        dir: dir.path().to_path_buf(),
        max_bytes: 64 << 20,
        query_bytes: 64 << 20,
        min_free_bytes: 0,
        encrypted: true,
    })
    .unwrap();
    let store = Store::in_memory(Default::default());
    let mut ctx = Ctx::new(store.snapshot());
    ctx.mem_limit = 512 << 10;
    ctx.spill = Some(Arc::new(spill.query(None)));
    ctx.enable_cursor_accounting().unwrap();
    let ctx = ctx.into_shared();
    let vars: Vec<_> = (0..10).map(|i| ctx.var(&format!("v{i}"))).collect();
    let node = Node::leaf(
        Kind::OrderBy {
            keys: vec![(Expr::Var(vars[0]), true)],
            limit: None,
        },
        vars.clone(),
        1.0,
        String::new(),
    );
    let baseline = ctx.live_bytes();
    for refuse in [false, true] {
        let mut sort = External::new(&ctx, &node, &vars).unwrap();
        sort.start(&ctx);
        let mut expected = Vec::new();
        for run in 0..20 {
            let mut batch = Buffer::new(&ctx, &vars, 512).unwrap();
            for i in 0..512 {
                let id = run * 512 + i;
                let mut row = [Id::from_i64(id).unwrap(); 10];
                row[0] = Id::from_i64(1950 + (id * 37 % 11)).unwrap();
                if id % 3 == 0 {
                    row[9] = Id::UNDEF;
                }
                batch.table.push_row(&row);
                expected.push(row);
            }
            sort.write_run(&ctx, batch).unwrap();
        }
        if refuse {
            let _hold = ctx.charge(ctx.memory_room() - 1024).unwrap();
            assert!(
                matches!(sort.finish(&ctx), Err(crate::Error::BudgetExceeded(b))
                if b.kind == crate::BudgetKind::Memory)
            );
        } else {
            sort.finish(&ctx).unwrap();
            assert!(sort.passes > 1);
            expected.sort_by_key(|r| r[0]);
            let mut at = 0;
            while let Some(batch) = sort.next(&ctx, 137).unwrap() {
                for i in 0..batch.table.len {
                    assert_eq!(batch.table.row(i), expected[at]);
                    at += 1;
                }
            }
            assert_eq!(at, expected.len());
        }
        drop(sort);
        assert_eq!(ctx.live_bytes(), baseline);
        assert_eq!(spill.reserved_bytes(), 0);
    }
}
