//! Incremental DISTINCT. Input ordered on every output column drops a row equal to the
//! one before it and keeps only the last row. Input ordered on some output columns
//! keeps a charged set of the rows of the current run of its first order column, since
//! equal rows lie in one such run, and empties it when the run ends (item 93). Other
//! input keeps a charged set of the rows emitted so far.
//!
//! Unordered input of a query that may spill deduplicates in passes (X08 §6.5). Once
//! the set of rows emitted would hold half the room the query had when the operator
//! started, it stops growing. Rows already in it are still dropped, and other rows are
//! written to one of [`PARTITIONS`] spill files chosen by a hash of the whole row. Once
//! the input ends the set is freed, and each file is deduplicated by a pass of its own,
//! which partitions what it passes on with another hash. Equal rows always land in the
//! same file, so each distinct row is emitted once. Rows from the files come after the
//! input's other rows, so this needs input with no order to keep.
//!
//! A numbered DISTINCT deduplicates below an ORDER BY whose keys it carries (item 85).
//! It adds to each input row its number in the input, deduplicates on the other
//! columns and keeps each row's first occurrence with its number. The sort above it
//! orders on its keys and then on that number, which gives the order that sorting
//! first and deduplicating after would give, whichever pass emitted the row.
use super::Buffer;
use crate::error::{Error, Result};
use crate::id::Id;
use crate::sparql::charged::IdBuildHasher;
use crate::sparql::charged::{Charged, Rows};
use crate::sparql::ctx::{Ctx, RetainedCharge, is_memory_refusal};
use crate::sparql::distinct::{adjacent, ordinal, rows_eq};
use crate::sparql::table::VarId;
use crate::spill::{QuerySpill, SpillKind, SpillReader, SpillRun, SpillWriter};
use std::sync::Arc;

/// A buffer of the set, charged on the query's retained account (item 1183).
type Held<V> = Charged<V, Option<RetainedCharge>>;

/// The rows emitted so far. A single column keeps its IDs, which avoids a heap key and
/// its hashing per row. Wider rows live in one flat arena of IDs, and a table holds
/// their row numbers, both on one charge of their allocations.
enum Seen {
    One(Held<hashbrown::HashSet<Id, IdBuildHasher>>),
    Many(Held<Rows>),
}

/// The file keeps its encryption key until the reader closes. Only the
/// writer buffers can return their credit when the partition is sealed.
struct Partition {
    run: Arc<SpillRun>,
    depth: u64,
    key_credit: Option<RetainedCharge>,
}

pub(super) struct Distinct {
    seen: Option<Seen>,
    /// Whether the input is ordered on every output column, so that equal rows are next
    /// to each other.
    adjacent: bool,
    /// The last row of the previous batch of ordered input.
    last: Option<Vec<Id>>,
    /// The column on which input that is not ordered on every output column is
    /// ordered, whose runs of one value hold every copy of a row (item 93).
    segment: Option<usize>,
    /// The value of the run the set holds.
    run: Option<Id>,
    /// Zero-column input: whether its one distinct row went out.
    emitted_empty: bool,
    /// The bytes of the empty state. The set's buffers charge their own.
    _charge: Option<RetainedCharge>,
    /// Where rows go once the set stops growing, when the query may spill.
    query: Option<Arc<QuerySpill>>,
    /// The set's bytes at which it stops growing.
    threshold: u64,
    /// Whether the set has stopped growing in this pass.
    frozen: bool,
    /// The rows this pass passes on, by partition.
    writers: Vec<Option<SpillWriter>>,
    writer_credit: Option<RetainedCharge>,
    frame_rows: usize,
    /// A SPARQL order can tie different IDs, for instance 1 and 1.0.
    value_segment: bool,
    /// The partitions later passes read, each with its partitioning depth.
    pending: Vec<Partition>,
    /// How many times the rows of this pass were partitioned.
    depth: u64,
    /// The partition this pass reads.
    source: Option<(SpillReader, Option<RetainedCharge>)>,
    source_frame_rows: usize,
    /// Whether the last column numbers the input rows and is not part of the key.
    numbered: bool,
    /// The number of the next input row.
    next_number: usize,
    /// What the plan reports.
    pub(super) spilled: u64,
    pub(super) passes: usize,
}

/// The spill files one pass divides the rows it passes on among.
const PARTITIONS: usize = 16;
/// The least set a pass keeps before it stops growing.
const MIN_PASS_BYTES: u64 = 256 << 10;
/// The longest run of a segmented DISTINCT that is compared row by row. The set grows for
/// it as for any run, but does not take its rows.
const SHORT_RUN: usize = 16;

/// Whether duplicates are adjacent and whether spill may reorder the rows.
pub(super) fn order_mode(
    keys: &[VarId],
    input_order: &[VarId],
    value_ordered: bool,
    numbered: bool,
) -> (bool, bool) {
    let adjacent = adjacent(keys, input_order);
    let can_reorder =
        !adjacent && !keys.is_empty() && (numbered || (input_order.is_empty() && !value_ordered));
    (adjacent, can_reorder)
}

impl Distinct {
    /// `value_ordered` tells that the input is in an order that operator orders do not
    /// record, such as an ORDER BY's, which forbids passing rows to later passes.
    /// `numbered` tells that the last of `vars` numbers the input rows, which the
    /// operator adds, and that the order the operator gives does not matter.
    pub(super) fn new(
        ctx: &Ctx,
        vars: &[VarId],
        input_order: &[VarId],
        value_ordered: bool,
        numbered: bool,
    ) -> Result<Self> {
        let keys = &vars[..vars.len() - usize::from(numbered)];
        let (adjacent, can_reorder) = order_mode(keys, input_order, value_ordered, numbered);
        // The first column of the input's order divides it into runs of one value, and
        // equal rows lie in one run. A numbered DISTINCT's order does not matter.
        let segment = (!adjacent && !numbered)
            .then(|| input_order.first())
            .flatten()
            .and_then(|first| keys.iter().position(|v| v == first));
        let base = 256 + vars.len() as u64 * 8;
        Ok(Self {
            seen: None,
            adjacent,
            last: None,
            segment,
            run: None,
            emitted_empty: false,
            _charge: ctx.retained_charge(base)?,
            // Rows read back from disk come last, which only unordered input allows.
            query: ctx.spill.as_ref().filter(|_| can_reorder).cloned(),
            threshold: 0,
            frozen: false,
            writers: Vec::new(),
            writer_credit: None,
            frame_rows: 0,
            value_segment: false,
            pending: Vec::new(),
            depth: 0,
            source: None,
            source_frame_rows: 0,
            numbered,
            next_number: 0,
            spilled: 0,
            passes: 0,
        })
    }

    pub(super) fn with_value_segment(mut self, column: Option<usize>) -> Self {
        if self.segment.is_none() && !self.adjacent && !self.numbered && self.query.is_none() {
            self.segment = column;
            self.value_segment = column.is_some();
        }
        self
    }

    /// A later partition may precede rows already emitted in the input's order.
    pub(super) fn may_reorder(&self) -> bool {
        self.query.is_some()
    }

    /// Under a tight spill budget, a populated set cannot grow again.
    /// Leave room for the partition writers, gather buffers and codec while
    /// the next input is live. Halving a write cannot shrink that input.
    pub(super) fn input_cap(&self, ctx: &Ctx, cap: usize) -> usize {
        if self.query.is_some()
            && let Some(Seen::One(ids)) = &self.seen
            && !ids.is_empty()
        {
            let room = ctx.memory_room();
            if room < self.threshold / 2 {
                let rows = room / 4 / size_of::<Id>() as u64;
                return cap.min(rows.max(1) as usize);
            }
        }
        cap
    }

    /// Add each input row's number as the last column, when the operator numbers rows.
    pub(super) fn number(&mut self, buffer: &mut Buffer, var: VarId) -> Result<()> {
        if !self.numbered {
            return Ok(());
        }
        let len = buffer.table.len;
        let first = self.next_number;
        buffer
            .charge
            .resize(buffer.charge.bytes().saturating_add(len as u64 * 8 + 64))?;
        let end = first
            .checked_add(len)
            .ok_or_else(|| Error::invalid("too many DISTINCT rows"))?;
        let column: Vec<Id> = (first..end).map(ordinal).collect::<Result<_>>()?;
        self.next_number = end;
        buffer.table.vars.push(var);
        buffer.table.cols.push(column);
        buffer.reconcile()
    }

    /// Whether rows passed to later passes are still to be read.
    pub(super) fn has_more(&self) -> bool {
        self.source.is_some()
            || !self.pending.is_empty()
            || self.writers.iter().any(Option::is_some)
    }

    /// The next rows of the partitions that passes passed on, deduplicated, once the
    /// input has ended.
    pub(super) fn drain(
        &mut self,
        ctx: &Arc<Ctx>,
        vars: &[VarId],
        cap: usize,
    ) -> Result<Option<Buffer>> {
        loop {
            if let Some((reader, _)) = &mut self.source {
                // Coalesce small codec frames in the admitted output batch.
                // A frame never straddles two passes, even when input is sparse.
                let max_frame = self.source_frame_rows;
                let room = ctx.memory_room() / (16 * 8 * vars.len().max(1) as u64);
                let target = cap.min(room as usize).max(max_frame);
                let mut buffer = Buffer::new(ctx, vars, target)?;
                let frame = ctx.charge(0)?;
                while target - buffer.table.len >= max_frame {
                    ctx.check()?;
                    let Some((columns, len)) = reader.next_frame_with(|n| frame.resize(n))? else {
                        self.source = None;
                        break;
                    };
                    reader.release_buffer();
                    for (to, from) in buffer.table.cols.iter_mut().zip(&columns) {
                        to.extend_from_slice(from);
                    }
                    buffer.table.len += len;
                }
                drop(frame);
                if buffer.table.len != 0 {
                    buffer.reconcile()?;
                    self.apply(ctx, &mut buffer)?;
                    if buffer.table.len > 0 {
                        return Ok(Some(buffer));
                    }
                    continue;
                }
            }
            for writer in std::mem::take(&mut self.writers).into_iter().flatten() {
                let run = writer.finish()?;
                self.spilled = self.spilled.saturating_add(run.bytes());
                let key_bytes = self
                    .query
                    .as_ref()
                    .expect("a spilling DISTINCT")
                    .file_key_bytes();
                let key_credit = match &mut self.writer_credit {
                    Some(credit) if key_bytes > 0 => credit
                        .split(ctx, key_bytes, key_bytes)?
                        .into_retained(key_bytes)?,
                    _ => None,
                };
                self.pending.push(Partition {
                    run: Arc::new(run),
                    depth: self.depth + 1,
                    key_credit,
                });
            }
            self.writer_credit = None;
            let Some(Partition {
                run,
                depth,
                key_credit,
            }) = self.pending.pop()
            else {
                return Ok(None);
            };
            // The previous pass's rows went out: free its set and read the next file.
            self.seen = None;
            self.frozen = false;
            // The pass sizes its set from the room it has when it starts.
            self.threshold = 0;
            self.depth = depth;
            self.source_frame_rows = run.max_frame_rows().max(1);
            self.source = Some((run.reader()?, key_credit));
            self.passes += 1;
        }
    }

    /// The bytes [`Self::pass_on`] gathers for `rows` rows of `width` columns.
    fn gather_bytes(rows: usize, width: usize) -> u64 {
        // The per-partition row vectors may double, including one old allocation.
        rows as u64 * (width as u64 * 8 + 24) + width as u64 * 48 + 1024
    }

    /// Write the rows of `buffer` marked in `passed` to the partitions of later passes,
    /// under a charge of [`Self::gather_bytes`] that the caller holds.
    fn pass_on(&mut self, buffer: &Buffer, passed: &[usize]) -> Result<()> {
        let query = self.query.clone().expect("a spilling DISTINCT");
        let table = &buffer.table;
        let mut parts: Vec<Vec<usize>> = vec![Vec::new(); PARTITIONS];
        let width = table.width() - usize::from(self.numbered);
        for &row in passed {
            let hash = super::joinspill::row_hash(
                self.depth,
                table.cols[..width].iter().map(|column| column[row]),
            );
            parts[(hash >> 60) as usize % PARTITIONS].push(row);
        }
        if self.writers.is_empty() {
            self.writers.resize_with(PARTITIONS, || None);
        }
        for (part, rows) in parts.iter().enumerate() {
            if rows.is_empty() {
                continue;
            }
            let columns: Vec<Vec<Id>> = table
                .cols
                .iter()
                .map(|column| rows.iter().map(|&row| column[row]).collect())
                .collect();
            let writer = &mut self.writers[part];
            if writer.is_none() {
                let mut opened = query.create(SpillKind::DistinctPartition, table.cols.len())?;
                opened.set_frame_rows(self.frame_rows);
                *writer = Some(opened);
            }
            let slices: Vec<&[Id]> = columns.iter().map(Vec::as_slice).collect();
            writer
                .as_mut()
                .expect("an open spill file")
                .write(&slices, rows.len())?;
        }
        Ok(())
    }

    pub(super) fn apply(&mut self, ctx: &Ctx, buffer: &mut Buffer) -> Result<()> {
        // The key's width: a row's number is not part of it.
        let width = buffer.table.width() - usize::from(self.numbered);
        let len = buffer.table.len;
        if width == 0 {
            let keep = usize::from(len > 0 && !self.emitted_empty);
            self.emitted_empty |= keep == 1;
            buffer.table.len = keep;
            return buffer.reconcile();
        }
        if self.adjacent {
            return self.apply_adjacent(ctx, buffer);
        }
        let output = if let Some(column) = self.segment {
            self.apply_segmented(ctx, buffer, column)?
        } else {
            if !self.reserve(ctx, width, len)? {
                return self.apply_frozen(ctx, buffer);
            }
            self.insert(ctx, buffer, 0..len, 0)?
        };
        for column in &mut buffer.table.cols {
            column.truncate(output);
        }
        buffer.table.len = output;
        buffer.reconcile()
    }

    /// Input ordered on a column: equal rows have equal values there and lie in one run of
    /// them, so the set holds one run at a time and starts again at each new value. The
    /// rows that pass keep the input's order. Returns how many rows pass, compacted to the
    /// front of the batch.
    fn apply_segmented(&mut self, ctx: &Ctx, buffer: &mut Buffer, column: usize) -> Result<usize> {
        let width = buffer.table.width() - usize::from(self.numbered);
        let len = buffer.table.len;
        let mut output = 0;
        let mut start = 0;
        while start < len {
            let id = buffer.table.cols[column][start];
            let mut end = start + 1;
            while end < len && buffer.table.cols[column][end] == id {
                end += 1;
            }
            let same_run = match self.run {
                Some(prev) if prev == id => true,
                Some(prev) if self.value_segment => {
                    use crate::sparql::sortkey::SortKey;
                    let scratch = ctx.charge(0)?;
                    let key = |v| ctx.value_checked_into(v, &scratch).map(SortKey::new);
                    key(prev)?.cmp(&key(id)?).is_eq()
                }
                _ => false,
            };
            if !same_run {
                self.restart()?;
                self.run = Some(id);
            }
            // A query without spill never freezes the set.
            let fits = self.reserve(ctx, width, end - start)?;
            debug_assert!(fits, "a segmented DISTINCT does not spill");
            // A short run that starts and ends in this batch is not added to the set, since
            // every copy of its rows is here. The set still makes its room above, because
            // a set that skipped it could need a larger admission at a later run, whose
            // growth holds the old and the new allocation together. Different IDs can tie
            // in a value order, so there the next ID does not end the run.
            let short = !same_run && end < len && end - start <= SHORT_RUN && !self.value_segment;
            output = if short {
                short_run(ctx, &mut buffer.table.cols, width, start..end, output)?
            } else {
                self.insert(ctx, buffer, start..end, output)?
            };
            start = end;
        }
        Ok(output)
    }

    /// Empty the set for the next run of a segmented DISTINCT. A table whose capacity a
    /// long run left far larger than what it holds is freed, so that many short runs
    /// after a long one do not each clear its whole capacity.
    fn restart(&mut self) -> Result<()> {
        let oversized = match &self.seen {
            None => return Ok(()),
            Some(Seen::One(ids)) => ids.capacity() > 1024 && ids.len() * 8 < ids.capacity(),
            Some(Seen::Many(set)) => set.capacity() > 1024 && set.len() * 8 < set.capacity(),
        };
        if oversized {
            self.seen = None;
            return Ok(());
        }
        match self.seen.as_mut().expect("distinct state") {
            Seen::One(ids) => ids.clear(),
            Seen::Many(set) => set.clear(),
        }
        Ok(())
    }

    /// Room in the set for `len` more rows of `width` key columns. A one-column set
    /// grows on its charge, which admits its old and new allocations together, and a
    /// wider set admits its table's and its arena's growth as one before either
    /// allocates. Returns false when the set of a query that may spill stops growing
    /// instead, which it does before a growth that would take its predicted size to the
    /// pass's threshold, or when a growth is refused.
    fn reserve(&mut self, ctx: &Ctx, width: usize, len: usize) -> Result<bool> {
        if self.seen.is_none() {
            let account = ctx.retained_charge(0)?;
            self.seen = Some(if width == 1 && !self.numbered {
                Seen::One(Charged::empty(account)?)
            } else {
                Seen::Many(Charged::rows(width, account)?)
            });
        }
        if self.frozen {
            return Ok(false);
        }
        // What the set holds once it grows now, or zero when it has room, and the bytes
        // of the new allocations the growth makes.
        let (size, predicted, allocations) = match self.seen.as_ref().expect("distinct state") {
            Seen::One(ids) => (ids.len(), ids.growth(len), ids.growth(len)),
            Seen::Many(set) => (set.len(), set.growth(len), set.allocations(len)),
        };
        if predicted == 0 {
            return Ok(true);
        }
        let spills = self.query.is_some() && size > 0;
        if self.query.is_some() && self.threshold == 0 {
            self.threshold = (ctx.memory_room() / 2).max(MIN_PASS_BYTES);
        }
        // A set that holds rows also stops growing when the room is less than the
        // growth's new allocations taken whole. The growth itself needs less, since a
        // wider set frees its old table before its arena grows, but it would leave the
        // operators above the set, such as the sort above a numbered DISTINCT, too
        // little to work in.
        let room = ctx.memory_room();
        if spills
            && (predicted >= self.threshold || room < self.threshold / 2 || room < allocations)
        {
            self.frozen = true;
            return Ok(false);
        }
        let grown = match self.seen.as_mut().expect("distinct state") {
            Seen::One(ids) => ids.reserve(len),
            Seen::Many(set) => set.reserve(len, || ctx.check()),
        };
        match grown {
            Ok(()) => Ok(true),
            // A set that holds rows stops growing when it no longer fits, and a refusal
            // left its buffers as they were.
            Err(error) if spills && is_memory_refusal(&error) => {
                // A refusal the query recorded elsewhere, which the growth's check
                // returned, ends the query and does not freeze the set.
                ctx.check()?;
                self.frozen = true;
                Ok(false)
            }
            Err(error) => Err(error),
        }
    }

    /// Insert the rows `range` of `buffer` into the set, whose room [`Self::reserve`]
    /// made, and move the new ones to the front from row `output` on. Returns the
    /// number of rows at the front after them.
    fn insert(
        &mut self,
        ctx: &Ctx,
        buffer: &mut Buffer,
        range: std::ops::Range<usize>,
        mut output: usize,
    ) -> Result<usize> {
        let width = buffer.table.width() - usize::from(self.numbered);
        let seen = self.seen.as_mut().expect("distinct state");
        match seen {
            Seen::One(ids) => {
                let column = &mut buffer.table.cols[0];
                for row in range {
                    if row.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    let id = column[row];
                    if ids.insert_reserved(id) {
                        column[output] = id;
                        output += 1;
                    }
                }
            }
            Seen::Many(set) if width == 2 => {
                let (keys, rest) = buffer.table.cols.split_at_mut(2);
                let [first, second] = keys else {
                    unreachable!("two key columns")
                };
                for row in range {
                    if row.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    let key = [first[row], second[row]];
                    if !set.insert_pair_reserved(key) {
                        continue;
                    }
                    [first[output], second[output]] = key;
                    for column in &mut *rest {
                        column[output] = column[row];
                    }
                    output += 1;
                }
            }
            Seen::Many(set) => {
                let mut key = Vec::with_capacity(width);
                for row in range {
                    if row.is_multiple_of(1024) {
                        ctx.check()?;
                    }
                    key.clear();
                    key.extend(buffer.table.cols[..width].iter().map(|column| column[row]));
                    if !set.insert_reserved(&key, Rows::hash(&key)) {
                        continue;
                    }
                    for column in &mut buffer.table.cols {
                        column[output] = column[row];
                    }
                    output += 1;
                }
            }
        }
        Ok(output)
    }

    /// A set that no longer grows: rows in it are dropped and the others go to the
    /// partitions of later passes, so none is emitted now. The batch goes in ranges whose
    /// scratch fits, halving a range whose scratch is refused before any of its rows are
    /// written, so the rows of each partition keep their order. A refusal of the scratch
    /// of one row is the query's.
    fn apply_frozen(&mut self, ctx: &Ctx, buffer: &mut Buffer) -> Result<()> {
        let len = buffer.table.len;
        let (mut start, mut step) = (0, len.max(1));
        while start < len {
            let end = start + step.min(len - start);
            match self.freeze_range(ctx, buffer, start..end) {
                Ok(()) => start = end,
                Err(error) if end - start > 1 && is_memory_refusal(&error) => {
                    step = (end - start) / 2;
                }
                Err(error) => return Err(error),
            }
        }
        for column in &mut buffer.table.cols {
            column.clear();
        }
        buffer.table.len = 0;
        buffer.reconcile()
    }

    /// Pass on the rows `range` of `buffer` that the set does not hold. Its scratch is
    /// charged before any row is written, so a refusal of it writes nothing.
    fn freeze_range(
        &mut self,
        ctx: &Ctx,
        buffer: &Buffer,
        range: std::ops::Range<usize>,
    ) -> Result<()> {
        let width = buffer.table.width() - usize::from(self.numbered);
        let _rows = ctx.charge(range.len() as u64 * 8 + 64)?;
        let mut passed = Vec::with_capacity(range.len());
        {
            let seen = self.seen.as_ref().expect("distinct state");
            let mut key = Vec::with_capacity(width);
            for row in range {
                if row.is_multiple_of(1024) {
                    ctx.check()?;
                }
                let found = match seen {
                    Seen::One(ids) => ids.contains(&buffer.table.cols[0][row]),
                    Seen::Many(set) => {
                        key.clear();
                        key.extend(buffer.table.cols[..width].iter().map(|column| column[row]));
                        set.contains(&key, Rows::hash(&key))
                    }
                };
                if !found {
                    passed.push(row);
                }
            }
        }
        if passed.is_empty() {
            return Ok(());
        }
        let _gather = ctx.charge(Self::gather_bytes(passed.len(), buffer.table.cols.len()))?;
        // Admit every writer before the first write. A refused range can then
        // be halved and retried without duplicating any rows on disk.
        let query = self.query.as_ref().expect("a spilling DISTINCT");
        let columns = buffer.table.width();
        if self.writers.is_empty() {
            let mut rows = 16;
            loop {
                let resident = PARTITIONS as u64
                    * (size_of::<Option<SpillWriter>>() as u64
                        + query.file_key_bytes()
                        + 2 * (query.frame_payload_bytes(columns, rows) + 10 * rows as u64));
                if rows == 1 || resident <= ctx.memory_room() / 4 {
                    self.writer_credit = ctx.retained_charge(resident)?;
                    self.frame_rows = rows;
                    break;
                }
                rows /= 2;
            }
        }
        let codec =
            ctx.charge(query.frame_writer_bytes(columns, self.frame_rows.min(passed.len())));
        if codec.is_err() && self.writers.is_empty() {
            self.writer_credit = None;
        }
        let _codec = codec?;
        self.pass_on(buffer, &passed)
    }

    /// Ordered input: a row passes when it differs from the row before it, which for the
    /// first row of a batch is the last row of the previous batch.
    fn apply_adjacent(&mut self, ctx: &Ctx, buffer: &mut Buffer) -> Result<()> {
        let table = &mut buffer.table;
        let len = table.len;
        if len == 0 {
            return Ok(());
        }
        ctx.check()?;
        let _scratch = ctx.charge(len as u64 + table.width() as u64 * 8 + 64)?;
        let keys = &table.cols[..table.width() - usize::from(self.numbered)];
        let mut keep = vec![false; len];
        keep[0] = self
            .last
            .as_ref()
            .is_none_or(|last| keys.iter().zip(last).any(|(c, &v)| c[0] != v));
        for (row, retain) in keep.iter_mut().enumerate().skip(1) {
            *retain = !rows_eq(keys, row, row - 1);
        }
        let last: Vec<Id> = keys.iter().map(|c| c[len - 1]).collect();
        table.filter_rows(&keep);
        self.last = Some(last);
        buffer.reconcile()
    }
}

/// Deduplicate the rows `range`, which hold every copy of each other, on their first
/// `width` columns by comparing each with the rows kept so far. The kept rows move to the
/// front from row `output` on. Checks for cancellation at the rows [`Distinct::insert`]
/// does. Returns the number of rows at the front after them.
fn short_run(
    ctx: &Ctx,
    cols: &mut [Vec<Id>],
    width: usize,
    range: std::ops::Range<usize>,
    mut output: usize,
) -> Result<usize> {
    let first = output;
    for row in range {
        if row.is_multiple_of(1024) {
            ctx.check()?;
        }
        if (first..output).any(|kept| rows_eq(&cols[..width], kept, row)) {
            continue;
        }
        for column in &mut *cols {
            column[output] = column[row];
        }
        output += 1;
    }
    Ok(output)
}

/// Only an order-insensitive consumer may interleave the branches. Check
/// actual operator order before opening any head. Missing columns are
/// constant UNDEF and therefore impose no order requirement.
pub(super) fn sorted_union(ctx: &Arc<Ctx>, input: &mut super::Operator, vars: &[VarId]) -> bool {
    use super::State;
    use crate::sparql::plan::Kind;
    let union = if matches!(&input.state, State::Unary(n) if matches!(n.kind, Kind::Project(_))) {
        &mut input.children[0]
    } else {
        &mut *input
    };
    let n = union.children.len();
    if !matches!(union.state, State::Union { at: 0 })
        || !(2..=16).contains(&n)
        || vars.is_empty()
        || !vars.iter().all(|v| union.vars.contains(v))
    {
        return false;
    }
    for branch in &union.children {
        let plain = match &branch.state {
            State::Scan(scan) => scan.filter.is_empty(),
            State::Empty | State::Values { .. } | State::SharedValues { .. } => true,
            _ => false,
        };
        if !plain || !crate::sparql::distinct::ordered_projection(&branch.vars, &branch.order, vars)
        {
            return false;
        }
    }
    let Some(held) = crate::sparql::ctx::OwnedCharge::try_new_optional(
        ctx,
        (n * size_of::<Option<(Buffer, usize)>>() + vars.len() * size_of::<usize>() + 128) as u64,
    ) else {
        return false;
    };
    union.state = State::SortedUnion(Box::new(SortedUnion {
        heads: (0..n).map(|_| None).collect(),
        keys: vars
            .iter()
            .map(|v| union.vars.iter().position(|x| x == v).unwrap())
            .collect(),
        _held: held,
    }));
    union.order = vars.to_vec();
    input.order = vars.to_vec();
    true
}

/// Retain one bounded head per branch. The existing adjacent DISTINCT
/// removes duplicates across branches and across output batches.
pub(super) struct SortedUnion {
    heads: Vec<Option<(Buffer, usize)>>,
    keys: Vec<usize>,
    _held: crate::sparql::ctx::OwnedCharge,
}

impl SortedUnion {
    pub(super) fn next(
        &mut self,
        ctx: &Arc<Ctx>,
        children: &mut [super::Operator],
        options: &super::CursorOptions,
        vars: &[VarId],
        cap: usize,
    ) -> Result<Option<Buffer>> {
        let mut out = Buffer::new(ctx, vars, cap)?;
        while out.table.len < cap {
            if out.table.len.is_multiple_of(1024) {
                ctx.check()?;
            }
            for (child, head) in children.iter_mut().zip(&mut self.heads) {
                if head.is_none()
                    && !child.done
                    && let Some(mut b) = child.next(ctx, options, cap.min(64))?
                {
                    b.project(vars)?;
                    *head = Some((b, 0));
                }
            }
            let Some((i, _)) = self
                .heads
                .iter()
                .enumerate()
                .filter_map(|(i, h)| h.as_ref().map(|x| (i, x)))
                .min_by(|(_, (a, x)), (_, (b, y))| {
                    self.keys
                        .iter()
                        .map(|&k| a.table.cols[k][*x].cmp(&b.table.cols[k][*y]))
                        .find(|o| o.is_ne())
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
            else {
                break;
            };
            let (batch, at) = self.heads[i].as_mut().unwrap();
            for (dest, src) in out.table.cols.iter_mut().zip(&batch.table.cols) {
                dest.push(src[*at]);
            }
            out.table.len += 1;
            *at += 1;
            if *at == batch.table.len {
                self.heads[i] = None;
            }
        }
        Ok((out.table.len != 0).then_some(out))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, StoreOptions};

    /// The bytes and capacities of the set's table and row arena.
    fn sizes(distinct: &Distinct) -> (u64, u64, usize, usize) {
        match distinct.seen.as_ref().expect("distinct state") {
            Seen::Many(set) => (
                set.table_bytes(),
                set.arena_bytes(),
                set.capacity(),
                set.arena_capacity(),
            ),
            Seen::One(_) => panic!("these cases keep a row arena"),
        }
    }

    fn lens(distinct: &Distinct) -> (usize, usize) {
        match distinct.seen.as_ref().expect("distinct state") {
            Seen::Many(set) => (set.len(), set.arena_len()),
            Seen::One(_) => unreachable!(),
        }
    }

    /// What the second batch of [`growth`] should do.
    #[derive(Clone, Copy, PartialEq, Debug)]
    enum Expect {
        /// The table doubles and the arena grows to the table's room.
        Grows,
        /// The arena's growth to the table's room does not fit, and it grows to what
        /// it needs.
        Exact,
        /// Not even that fits.
        Refused,
        /// The set of a spilling query stops growing.
        Freezes,
    }

    /// A DISTINCT over 32 rows and then 40 more, of which eight repeat earlier rows, under
    /// `limit`. Hashbrown rounds 32 entries to room for 56 and the arena takes the 32 rows
    /// the batch needs, so the second batch grows both, the arena to the table's room of
    /// 112. They grow one after the other on one charge, which
    /// admits the larger of the two growths before either, and not both.
    /// Returns the room the batch needs with the arena at the table's room and with the
    /// arena at what it needs, read from the buffers' sizes.
    fn growth(limit: u64, numbered: bool, spill_on: bool, expect: Expect) -> (u64, u64) {
        let tmp = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: tmp.path().to_path_buf(),
            max_bytes: 1 << 30,
            query_bytes: 1 << 30,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.var("value");
        ctx.var("second");
        ctx.mem_limit = limit;
        if spill_on {
            ctx.spill = Some(Arc::new(spill.query(None)));
        }
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let baseline = ctx.live_bytes();
        let mut distinct = Distinct::new(&ctx, &[0, 1], &[], false, numbered).unwrap();
        let batch = |first: i64, len: usize| {
            let mut buffer = Buffer::new(&ctx, &[0, 1], len).unwrap();
            for i in first..first + len as i64 {
                buffer.table.cols[0].push(Id::from_i64(i).unwrap());
                let second = if numbered {
                    // The second batch repeats eight keys with later input numbers.
                    i + if first == 24 { 8 } else { 0 }
                } else {
                    i * 2
                };
                buffer.table.cols[1].push(Id::from_i64(second).unwrap());
            }
            buffer.table.len = len;
            buffer.reconcile().unwrap();
            buffer
        };
        let collect = |buffer: &Buffer| -> Vec<(Id, Id)> {
            buffer.table.cols[0]
                .iter()
                .copied()
                .zip(buffer.table.cols[1].iter().copied())
                .collect()
        };
        let mut first = batch(0, 32);
        distinct.apply(&ctx, &mut first).unwrap();
        let mut output = collect(&first);
        drop(first);
        let width = if numbered { 1 } else { 2 };
        let (old_table, old_arena, hash, arena) = sizes(&distinct);
        assert_eq!(
            (hash, arena),
            (56, 32 * width),
            "a first growth sizes the arena to the batch, not the table's rounded room"
        );
        let rest = ctx.live_bytes() - old_table - old_arena;
        let neighbor = ctx
            .retained_charge(if expect == Expect::Freezes {
                800 << 10
            } else {
                4096
            })
            .unwrap();
        let mut next = batch(24, 40);
        let other = ctx.live_bytes() - old_table - old_arena;
        let result = distinct.apply(&ctx, &mut next);
        let (table, arena_bytes, hash_now, arena_now) = sizes(&distinct);
        match expect {
            Expect::Refused => {
                assert!(matches!(result, Err(Error::BudgetExceeded(_))));
                // The pair is refused before either buffer allocates, so the table, the
                // arena and the rows are as they were.
                assert_eq!((table, hash_now), (old_table, hash));
                assert_eq!((arena_bytes, arena_now), (old_arena, arena));
                assert_eq!(lens(&distinct), (32, 32 * width));
            }
            Expect::Freezes => {
                result.unwrap();
                assert!(distinct.frozen, "a growth must be a freeze point");
                assert_eq!((hash_now, arena_now), (hash, arena));
                assert_eq!(next.table.len, 0);
                assert!(distinct.has_more());
            }
            Expect::Grows | Expect::Exact => {
                result.unwrap();
                assert_eq!(hash_now, 112);
                // the exact need is room for every row of the batch
                let grown = if expect == Expect::Grows { 112 } else { 72 };
                assert_eq!(arena_now, grown * width);
                assert_eq!(lens(&distinct), (64, 64 * width));
                let needed =
                    other + (old_table + table + old_arena).max(table + old_arena + arena_bytes);
                assert!(
                    ctx.mem_peak() >= needed,
                    "peak {} missed the growths, which need {needed}",
                    ctx.mem_peak()
                );
            }
        }
        let (table, arena_bytes, _, _) = sizes(&distinct);
        let first_growth = old_table + table + old_arena;
        let full = other + first_growth.max(table + old_arena + (112 * width) as u64 * 8);
        let exact = other + first_growth.max(table + old_arena + (72 * width) as u64 * 8);
        if expect != Expect::Refused {
            output.extend(collect(&next));
        }
        drop(next);
        drop(neighbor);
        assert_eq!(
            ctx.live_bytes()
                - table
                - arena_bytes
                - distinct
                    .writer_credit
                    .as_ref()
                    .map_or(0, RetainedCharge::bytes),
            rest,
            "the set charges what it holds"
        );
        if expect != Expect::Refused {
            while let Some(buffer) = distinct.drain(&ctx, &[0, 1], 1024).unwrap() {
                output.extend(collect(&buffer));
            }
            // Both spill modes must match the eager first-occurrence result,
            // including the row numbers carried by numbered DISTINCT.
            output.sort_unstable();
            let expected: Vec<_> = (0..64)
                .map(|i| {
                    (
                        Id::from_i64(i).unwrap(),
                        Id::from_i64(if numbered {
                            i + if i >= 32 { 8 } else { 0 }
                        } else {
                            i * 2
                        })
                        .unwrap(),
                    )
                })
                .collect();
            assert_eq!(output, expected);
        }
        drop(distinct);
        assert_eq!(ctx.live_bytes(), baseline);
        assert_eq!(spill.reserved_bytes(), 0);
        (full, exact)
    }

    #[test]
    fn set_growth_is_charged_and_denied_before_allocation() {
        for numbered in [false, true] {
            let (full, exact) = growth(1 << 20, numbered, false, Expect::Grows);
            assert!(exact < full);
            growth(full - 1, numbered, false, Expect::Exact);
            growth(exact - 1, numbered, false, Expect::Refused);
            growth(1 << 20, numbered, true, Expect::Grows);
        }
    }

    #[test]
    fn set_growth_can_freeze_and_drain() {
        for numbered in [false, true] {
            growth(1 << 20, numbered, true, Expect::Freezes);
        }
    }

    #[test]
    fn encrypted_distinct_keeps_each_partition_key_charged_through_readback() {
        let tmp = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: tmp.path().to_path_buf(),
            max_bytes: 1 << 30,
            query_bytes: 1 << 30,
            min_free_bytes: 0,
            encrypted: true,
        })
        .unwrap();
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.var("value");
        ctx.mem_limit = 1 << 20;
        ctx.spill = Some(Arc::new(spill.query(None)));
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let baseline = ctx.live_bytes();
        let key = ctx.spill.as_ref().unwrap().file_key_bytes();
        assert!(key > 0);
        let mut distinct = Distinct::new(&ctx, &[0], &[], false, false).unwrap();
        let base = ctx.live_bytes();
        // Force a spill, then repartition the first run while its siblings wait.
        distinct.frozen = true;
        let mut buffer = Buffer::new(&ctx, &[0], 4096).unwrap();
        for i in 0..4096 {
            buffer.table.push_row(&[Id::from_i64(i).unwrap()]);
        }
        distinct.apply(&ctx, &mut buffer).unwrap();
        drop(buffer);
        let mut rows = 0;
        let mut nested = false;
        while let Some(buffer) = distinct.drain(&ctx, &[0], 1).unwrap() {
            rows += buffer.table.len;
            drop(buffer);
            if distinct.passes == 1 {
                distinct.frozen = true;
            }
            let files = distinct.pending.len() + usize::from(distinct.source.is_some());
            nested |= distinct.depth > 1 && files > PARTITIONS;
            let Some(Seen::One(ids)) = &distinct.seen else {
                unreachable!()
            };
            assert_eq!(
                ctx.live_bytes(),
                base + ids.bytes()
                    + distinct
                        .writer_credit
                        .as_ref()
                        .map_or(0, RetainedCharge::bytes)
                    + files as u64 * key
            );
        }
        assert!(nested);
        assert_eq!(rows, 4096);
        assert_eq!(spill.reserved_bytes(), 0);
        drop(distinct);
        assert_eq!(ctx.live_bytes(), baseline);
    }

    /// A one-column set of a query that may spill stops growing once the table it would
    /// grow to reaches the pass's threshold, which is predicted from the table's own
    /// bound and not from row bytes the set does not keep. The rows it passes on come
    /// back from later passes, each once.
    #[test]
    fn a_one_column_set_freezes_at_its_predicted_table() {
        let tmp = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: tmp.path().to_path_buf(),
            max_bytes: 1 << 30,
            query_bytes: 1 << 30,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.var("value");
        ctx.mem_limit = 1 << 20;
        ctx.spill = Some(Arc::new(spill.query(None)));
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let baseline = ctx.live_bytes();
        let mut distinct = Distinct::new(&ctx, &[0], &[], false, false).unwrap();
        let (rows, batch) = (100_000i64, 1000i64);
        let mut output = Vec::new();
        let mut largest = 0;
        for first in (0..rows).step_by(batch as usize) {
            let mut buffer = Buffer::new(&ctx, &[0], batch as usize).unwrap();
            // every value twice, half the input apart
            for i in first..first + batch {
                buffer.table.cols[0].push(Id::from_i64(i % (rows / 2)).unwrap());
            }
            buffer.table.len = batch as usize;
            buffer.reconcile().unwrap();
            distinct.apply(&ctx, &mut buffer).unwrap();
            output.extend(buffer.table.cols[0].iter().copied());
            if let Some(Seen::One(ids)) = &distinct.seen {
                largest = largest.max(ids.bytes());
                assert_eq!(ids.bytes(), ids.allocation_size() as u64);
            }
        }
        assert!(distinct.frozen, "the set must stop growing");
        // the threshold is half the room the query had, at least 256 KiB
        assert!(
            largest < distinct.threshold,
            "{largest} {}",
            distinct.threshold
        );
        while let Some(buffer) = distinct.drain(&ctx, &[0], 1024).unwrap() {
            output.extend(buffer.table.cols[0].iter().copied());
        }
        assert!(distinct.passes > 0 && distinct.spilled > 0);
        output.sort_unstable();
        let expected: Vec<Id> = (0..rows / 2).map(|i| Id::from_i64(i).unwrap()).collect();
        assert_eq!(output, expected);
        drop(distinct);
        assert_eq!(ctx.live_bytes(), baseline);
        assert_eq!(spill.reserved_bytes(), 0);
    }

    /// `count` batches of `rows` new rows each, of `width` columns, under a budget that
    /// sets the pass's threshold at its least and leaves `room` bytes when the second
    /// batch arrives. Every row comes out once, and every charge returns. Returns
    /// whether the set stopped growing at the second batch, whether its buffers kept
    /// the sizes they had before it, and those sizes.
    fn batches(width: usize, rows: usize, room: u64, count: usize) -> (bool, bool, (u64, u64)) {
        let tmp = tempfile::tempdir().unwrap();
        let spill = crate::spill::Spill::open(&crate::spill::SpillOptions {
            dir: tmp.path().to_path_buf(),
            max_bytes: 1 << 30,
            query_bytes: 1 << 30,
            min_free_bytes: 0,
            encrypted: false,
        })
        .unwrap();
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.var("value");
        ctx.var("second");
        // the room at the first growth is below twice the least pass, so the threshold
        // is the least pass
        ctx.mem_limit = 512 << 10;
        ctx.spill = Some(Arc::new(spill.query(None)));
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let baseline = ctx.live_bytes();
        let vars: Vec<VarId> = (0..width as VarId).collect();
        let mut distinct = Distinct::new(&ctx, &vars, &[], false, false).unwrap();
        let value = |i: usize, c: usize| Id::from_i64((i * (c + 1)) as i64).unwrap();
        let collect = |buffer: &Buffer, output: &mut Vec<Vec<Id>>| {
            for row in 0..buffer.table.len {
                output.push(buffer.table.cols.iter().map(|c| c[row]).collect());
            }
        };
        let mut output = Vec::new();
        let mut neighbor = None;
        let mut froze = false;
        let (mut before, mut after) = ((0, 0), (0, 0));
        let sizes = |distinct: &Distinct| match distinct.seen.as_ref().expect("distinct state") {
            Seen::One(ids) => (ids.bytes(), 0),
            Seen::Many(set) => (set.table_bytes(), set.arena_bytes()),
        };
        for b in 0..count {
            let mut buffer = Buffer::new(&ctx, &vars, rows).unwrap();
            for (c, column) in buffer.table.cols.iter_mut().enumerate() {
                column.extend((b * rows..(b + 1) * rows).map(|i| value(i, c)));
            }
            buffer.table.len = rows;
            buffer.reconcile().unwrap();
            if b == 1 {
                let free = ctx.memory_room();
                assert!(free > room, "{free} bytes of room");
                neighbor = ctx.retained_charge(free - room).unwrap();
                assert_eq!(ctx.memory_room(), room);
                before = sizes(&distinct);
            }
            distinct
                .apply(&ctx, &mut buffer)
                .unwrap_or_else(|e| panic!("batch {b} with {room} bytes of room: {e}"));
            if b == 1 {
                froze = distinct.frozen;
                after = sizes(&distinct);
            }
            collect(&buffer, &mut output);
        }
        while let Some(buffer) = distinct.drain(&ctx, &vars, 1024).unwrap() {
            collect(&buffer, &mut output);
        }
        output.sort_unstable();
        let expected: Vec<Vec<Id>> = (0..count * rows)
            .map(|i| (0..width).map(|c| value(i, c)).collect())
            .collect();
        assert_eq!(output.len(), expected.len(), "every row once");
        assert_eq!(output, expected);
        drop(neighbor);
        drop(distinct);
        assert_eq!(ctx.live_bytes(), baseline);
        assert_eq!(spill.reserved_bytes(), 0);
        assert!(before.0 > 0, "the set holds the first batch");
        (froze, after == before, after)
    }

    /// The pair's growth at the second batch admits 135,184 bytes, and its new table
    /// and arena take 155,680 bytes whole, with the 16-byte control groups of SSE2.
    /// With room between the two the set stops growing, as it did before its buffers
    /// were charged, and leaves that room to the operators above it. With 8-byte groups
    /// the new table is 8 bytes smaller, and the same rooms give the same results.
    #[test]
    fn a_growth_leaves_the_room_of_its_new_allocations() {
        let (froze, kept, after) = batches(2, 3584, 145_000, 2);
        assert!(froze, "the set must stop growing");
        assert!(kept, "neither buffer grows, and they hold {after:?}");
        let (froze, _, _) = batches(2, 3584, 155_680, 2);
        assert!(!froze, "the new allocations fit");
    }

    /// A set that grows where a formula of its final size would have frozen it holds
    /// more when it stops growing later, and its frozen batch passes rows on in
    /// smaller ranges where its scratch does not fit at once.
    #[test]
    fn a_later_freeze_passes_rows_on_in_ranges_that_fit() {
        let (froze, _, _) = batches(2, 3584, 160_000, 3);
        assert!(!froze, "the pair fits at the second batch");
        let (froze, _, _) = batches(1, 7168, 180_000, 3);
        assert!(!froze, "the table fits at the second batch");
    }

    /// Runs of every length around [`SHORT_RUN`], split at every kind of batch boundary,
    /// keep the first occurrence of each row in the input's order, for every key width
    /// and segment column, and charge only the set.
    #[test]
    fn segmented_runs_keep_first_occurrences_across_batches() {
        let store = Store::in_memory(StoreOptions::default());
        for width in 1..=3usize {
            for segment in 0..width {
                for batch in [1, 7, 16, 17, 64, 1000] {
                    let mut ctx = Ctx::new(store.snapshot());
                    for name in ["a", "b", "c"] {
                        ctx.var(name);
                    }
                    ctx.enable_cursor_accounting().unwrap();
                    let ctx = Arc::new(ctx);
                    ctx.attach_owner();
                    let baseline = ctx.live_bytes();
                    let vars: Vec<VarId> = (0..width as VarId).collect();
                    // `segment` is ordered. The other columns repeat within a run, and
                    // their values repeat in other runs.
                    let mut rows: Vec<Vec<Id>> = Vec::new();
                    let lengths = [1, 2, 15, 16, 17, 40, 3, 1, 1, 90, 5, 16, 1];
                    for (run, &len) in lengths.iter().cycle().take(40).enumerate() {
                        for i in 0..len {
                            let row = (0..width).map(|c| {
                                let value = if c == segment { run } else { i * (c + 3) % 11 };
                                Id::from_i64(value as i64).unwrap()
                            });
                            rows.push(row.collect());
                        }
                    }
                    let mut distinct =
                        Distinct::new(&ctx, &vars, &[vars[segment]], false, false).unwrap();
                    // One column that is ordered has its equal rows adjacent.
                    assert_eq!(distinct.adjacent, width == 1);
                    let base = ctx.live_bytes();
                    let mut output = Vec::new();
                    for chunk in rows.chunks(batch) {
                        let mut buffer = Buffer::new(&ctx, &vars, chunk.len()).unwrap();
                        for row in chunk {
                            buffer.table.push_row(row);
                        }
                        distinct.apply(&ctx, &mut buffer).unwrap();
                        for row in 0..buffer.table.len {
                            output
                                .push(buffer.table.cols.iter().map(|c| c[row]).collect::<Vec<_>>());
                        }
                        drop(buffer);
                        let held = match &distinct.seen {
                            None => 0,
                            Some(Seen::One(ids)) => ids.bytes(),
                            Some(Seen::Many(set)) => set.bytes(),
                        };
                        assert_eq!(ctx.live_bytes(), base + held);
                    }
                    let mut seen = std::collections::HashSet::new();
                    rows.retain(|row| seen.insert(row.clone()));
                    assert_eq!(
                        output, rows,
                        "width {width} segment {segment} batch {batch}"
                    );
                    drop(distinct);
                    assert_eq!(ctx.live_bytes(), baseline);
                }
            }
        }
    }

    /// A short run makes the room in the set that it would need there, so that a later run
    /// grows from the size it always did. With 512 bytes for the set, a run of 16 rows is
    /// admitted at 448 and its allocations serve a run of 16 split over two batches. A set
    /// first grown for the 14 rows of that run in the first batch would need 672 bytes for
    /// the other two, and a segmented DISTINCT cannot spill.
    #[test]
    fn a_short_run_keeps_the_admissions_of_later_runs() {
        const ROOM: u64 = 512;
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.var("a");
        ctx.var("b");
        ctx.mem_limit = 1 << 20;
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let baseline = ctx.live_bytes();
        let mut distinct = Distinct::new(&ctx, &[0, 1], &[0], false, false).unwrap();
        let first: Vec<_> = (0..16)
            .map(|b| (1, b))
            .chain((0..14).map(|b| (2, b)))
            .collect();
        let second = vec![(2, 14), (2, 15)];
        for rows in [first, second] {
            let mut buffer = Buffer::new(&ctx, &[0, 1], rows.len()).unwrap();
            for &(a, b) in &rows {
                buffer
                    .table
                    .push_row(&[Id::from_i64(a).unwrap(), Id::from_i64(b).unwrap()]);
            }
            buffer.reconcile().unwrap();
            let set = match &distinct.seen {
                None => 0,
                Some(Seen::One(ids)) => ids.bytes(),
                Some(Seen::Many(set)) => set.bytes(),
            };
            // everything but the set's 512 bytes is taken
            let free = ctx.memory_room() + set;
            let neighbor = ctx.retained_charge(free - ROOM).unwrap();
            assert_eq!(ctx.memory_room() + set, ROOM);
            distinct.apply(&ctx, &mut buffer).unwrap();
            assert_eq!(buffer.table.len, rows.len());
            assert_eq!(
                sizes(&distinct).2,
                28,
                "the room of the first run's 16 rows"
            );
            drop(neighbor);
        }
        drop(distinct);
        assert_eq!(ctx.live_bytes(), baseline);
    }

    /// A short run checks for cancellation at the row on the 1,024-row boundary, after the
    /// rows before it, and a run that ends there does not check.
    #[test]
    fn a_short_run_checks_at_the_row_boundary() {
        use crate::sparql::ctx::CHECKS;
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let column = || -> Vec<Id> { (0..2048).map(|i| Id::from_i64(i).unwrap()).collect() };
        for (range, expected) in [(1008..1024, 0), (1009..1025, 1), (1024..1040, 1)] {
            let mut cols = vec![column()];
            let before = CHECKS.with(std::cell::Cell::get);
            assert_eq!(short_run(&ctx, &mut cols, 1, range, 0).unwrap(), 16);
            assert_eq!(CHECKS.with(std::cell::Cell::get) - before, expected);
        }
        ctx.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let mut cols = vec![column()];
        let error = short_run(&ctx, &mut cols, 1, 1009..1025, 0).unwrap_err();
        assert!(matches!(error, Error::Cancelled), "{error}");
        // the 15 rows before the boundary moved, and the row on it did not
        assert_eq!(cols[0][..15], column()[1009..1024]);
        assert_eq!(cols[0][15], column()[15]);
    }

    /// A set that a long run grew is freed at the second run after it, although short
    /// runs do not add their rows to the set.
    #[test]
    fn short_runs_free_the_set_of_a_long_run() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.var("a");
        ctx.var("b");
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        let mut distinct = Distinct::new(&ctx, &[0, 1], &[0], false, false).unwrap();
        let mut apply = |rows: &[(i64, i64)]| {
            let mut buffer = Buffer::new(&ctx, &[0, 1], rows.len()).unwrap();
            for &(a, b) in rows {
                buffer
                    .table
                    .push_row(&[Id::from_i64(a).unwrap(), Id::from_i64(b).unwrap()]);
            }
            distinct.apply(&ctx, &mut buffer).unwrap();
            (buffer.table.len, sizes(&distinct).2)
        };
        let long: Vec<_> = (0..4000).map(|b| (0, b)).collect();
        let (len, capacity) = apply(&long);
        assert_eq!(len, 4000);
        assert!(capacity > 1024);
        // The first short run empties the full set and the second frees it.
        let (len, capacity) = apply(&[(1, 1), (2, 1), (2, 1), (3, 1), (4, 1)]);
        assert_eq!(len, 4);
        assert!(capacity <= 1024, "{capacity} rows of room");
    }
}
