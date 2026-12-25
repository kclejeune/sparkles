//! Exact-file, read-only history attachment for a cold retained origin.
//! It has no writer, recovery, retention or sidecar-index capability.
use super::*;
#[path = "structure.rs"]
mod structure;
use crate::store::cold::{ColdBudget, Loaded};

pub(super) struct CapturedSegment {
    first: u64,
    pub(super) extent: u64,
    file: File,
}

pub(super) struct ReadOnlyLog {
    pub(super) segments: Vec<CapturedSegment>,
    /// A caller can narrow this bound, but cannot read a later branch state.
    pub(super) through: u64,
    /// Proven branch head bounds time-selection metadata. Row scans still stop
    /// at through, matching ordinary query time resolution followed by clipping.
    head: u64,
}

impl ReadOnlyLog {
    /// The caller holds the origin's opening and retention guards until capture
    /// finishes. Later reads use these descriptors, never reopen their paths.
    pub(super) fn capture(
        root: &Path,
        dataset: uuid::Uuid,
        through: u64,
        head: u64,
        budget: &mut ColdBudget<'_>,
    ) -> Result<Loaded<Self>> {
        budget.check(0)?;
        if through > head {
            return Err(Error::Corrupt(
                "history view is beyond its proven branch head".into(),
            ));
        }
        let start = budget.used();
        // Include directory iteration buffers and transient names/paths before
        // asking the filesystem for entries, rather than charging after collection.
        let scratch = (64 << 10) + root.as_os_str().len() as u64 * 4;
        budget.charge(scratch)?;
        let result: Result<Self> = (|| {
            let dir = root.join(CHANGES_DIR);
            let entries = match std::fs::read_dir(&dir) {
                Ok(entries) => Some(entries),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            let mut segments = Vec::new();
            for entry in entries.into_iter().flatten() {
                budget.key_step("history log segment", segments.len())?;
                let entry = entry?;
                let name = entry.file_name();
                let Some(name) = name.to_str() else {
                    continue;
                };
                let Some((first, "log")) = segment_name(name) else {
                    continue;
                };
                if first > head {
                    continue;
                }
                let mut file = File::open(entry.path())?;
                let extent = file.metadata()?.len();
                let mut header = [0; SEG_HEADER];
                if extent < SEG_HEADER as u64 {
                    return Err(Error::HistoryUnsupported(
                        "a retained origin has an incomplete history-log header".into(),
                    ));
                }
                file.read_exact(&mut header)?;
                budget.check(0)?;
                if &header[..8] != SEG_MAGIC {
                    return Err(Error::Corrupt(
                        "retained history log has no segment magic".into(),
                    ));
                }
                crate::formats::CHANGE_LOG.check(
                    "retained history log",
                    u32::from_le_bytes(header[8..12].try_into().unwrap()),
                    None,
                )?;
                if header[16..32] != *dataset.as_bytes() {
                    return Err(Error::Corrupt(
                        "retained history log has another dataset identity".into(),
                    ));
                }
                let need = segments.len() + 1;
                budget.reserve(&mut segments, need)?;
                segments.push(CapturedSegment {
                    first,
                    extent,
                    file,
                });
            }
            budget.sort_by(&mut segments, |a, b| a.first.cmp(&b.first))?;
            for pair in segments.windows(2) {
                budget.check(0)?;
                if pair[0].first == pair[1].first {
                    return Err(Error::Corrupt(
                        "retained history log has duplicate segment identities".into(),
                    ));
                }
            }
            Ok(Self {
                segments,
                through,
                head,
            })
        })();
        // All directory handles and temporary path values have dropped here.
        budget.release(scratch);
        let value = match result {
            Ok(value) => value,
            Err(error) => {
                budget.release(budget.used() - start);
                return Err(error);
            }
        };
        if let Err(error) = (|| {
            budget.key_step("history capture envelope", 0)?;
            budget.charge(std::mem::size_of::<Self>() as u64 + 64)
        })() {
            drop(value);
            budget.release(budget.used() - start);
            return Err(error);
        }
        Ok(Loaded {
            value,
            charge: budget.used() - start,
        })
    }
}

impl CapturedSegment {
    /// A torn or damaged suffix ends the valid prefix, as in the ordinary codec.
    /// The caller never scans past the captured file extent. Owned record memory
    /// belongs to query execution, not the earlier view-preparation allowance.
    fn body_at<C: Control>(&self, offset: u64, control: &C) -> Result<Option<Vec<u8>>> {
        read_file_frame_with::<true, _>(
            &self.file,
            offset,
            Some(self.extent),
            false,
            false,
            control,
            &mut |_| Ok(()),
        )
    }

    /// [`CapturedSegment::body_at`], with the body and the term table that its decoding
    /// makes charged to `held` before each is allocated.
    fn body_charged<C: Control>(
        &self,
        offset: u64,
        control: &C,
        held: Option<&mut BudgetGuard<'_>>,
    ) -> Result<Option<Vec<u8>>> {
        let Some(held) = held else {
            return self.body_at(offset, control);
        };
        let Some(body) = self.body_at_admitted(offset, control, &mut |b| held.resize(b))? else {
            return Ok(None);
        };
        let Some(f) = footprint_with(&body, control)? else {
            return Ok(None);
        };
        // a term table that grows holds the old one beside it
        held.resize(
            (body.capacity() as u64)
                .saturating_add(f.meta)
                .saturating_add(f.terms.saturating_mul(2)),
        )?;
        Ok(Some(body))
    }

    /// [`CapturedSegment::body_at`], telling `admit` the body's length before the body
    /// is allocated (item 829).
    fn body_at_admitted<C: Control>(
        &self,
        offset: u64,
        control: &C,
        admit: &mut impl FnMut(u64) -> Result<()>,
    ) -> Result<Option<Vec<u8>>> {
        read_file_frame_with::<true, _>(
            &self.file,
            offset,
            Some(self.extent),
            false,
            false,
            control,
            admit,
        )
    }
}

#[cfg(test)]
#[path = "readonly_tests.rs"]
mod tests;

/// A record's table is required for positional term references. Changes remain
/// borrowed and are emitted one at a time instead of collecting all its quads.
enum RecordView<'a, Terms = Vec<Arc<[u8]>>> {
    Changes {
        meta: Arc<ChangeCommit>,
        terms: Terms,
        entries: &'a [u8],
        count: u64,
    },
    Summary(Arc<ChangeCommit>),
    Gap {
        from: u64,
        through: u64,
    },
}

type RecordVisitor<'a, Terms> = dyn FnMut(usize, u64, &RecordView<'_, Terms>) -> Result<bool> + 'a;

/// Validates all change entries in place and returns the borrowed slice `&'a [u8]` without
/// allocating a changes vector.
fn validate_borrowed_entries<'a, C: Control>(
    #[allow(unused_variables)] seq: u64,
    term_count: usize,
    count: usize,
    c: &mut Cur<'a>,
    control: &C,
) -> Result<Option<&'a [u8]>> {
    let start = c.i;
    // Validate the entire record before emitting a single row. A damaged
    // trailing reference must not expose a partial changes record.
    for _ in 0..count {
        control.check(0)?;
        #[cfg(test)]
        open_tests::observe(open_tests::Event::ReadOnlyReference(seq));
        if c.u8().is_none() {
            return Ok(None);
        }
        for _ in 0..4 {
            if c.varint()
                .is_none_or(|reference| reference >= term_count as u64)
            {
                return Ok(None);
            }
        }
    }
    Ok(Some(&c.b[start..c.i]))
}

struct ViewRecordSink {
    exact: bool,
}

impl<'a> RecordSink<'a> for ViewRecordSink {
    type Output = RecordView<'a>;
    type Terms = Vec<Arc<[u8]>>;

    fn make_terms<C: Control>(&mut self, count: usize, _control: &C) -> Result<Self::Terms> {
        let mut terms = Vec::new();
        if self.exact {
            terms.try_reserve_exact(count).map_err(|_| {
                Error::HistoryUnsupported("history term-table allocation was refused".into())
            })?;
        }
        Ok(terms)
    }

    fn push_term<C: Control>(
        &mut self,
        terms: &mut Self::Terms,
        _idx: usize,
        raw: &[u8],
        control: &C,
    ) -> Result<()> {
        control.check(0)?;
        if terms.len() == terms.capacity() {
            terms.try_reserve(1).map_err(|_| {
                Error::HistoryUnsupported("history term-table allocation was refused".into())
            })?;
        }
        terms.push(arc_bytes_with(raw, control)?);
        #[cfg(test)]
        open_tests::observe(open_tests::Event::ReadOnlyTermOwned);
        Ok(())
    }

    fn finish_changes<C: Control>(
        self,
        meta: Arc<ChangeCommit>,
        terms: Self::Terms,
        term_count: usize,
        count: usize,
        c: &mut Cur<'a>,
        control: &C,
    ) -> Result<Option<Self::Output>> {
        let Some(entries) = validate_borrowed_entries(meta.seq, term_count, count, c, control)?
        else {
            return Ok(None);
        };
        Ok(Some(RecordView::Changes {
            meta,
            terms,
            entries,
            count: count as u64,
        }))
    }

    fn finish_summary(self, meta: Arc<ChangeCommit>) -> Self::Output {
        RecordView::Summary(meta)
    }

    fn finish_gap(self, from: u64, through: u64) -> Self::Output {
        RecordView::Gap { from, through }
    }
}

struct TimestampRecordSink;

impl<'a> RecordSink<'a> for TimestampRecordSink {
    type Output = RecordView<'a, ()>;
    type Terms = ();

    fn make_terms<C: Control>(&mut self, _count: usize, _control: &C) -> Result<Self::Terms> {
        Ok(())
    }

    fn push_term<C: Control>(
        &mut self,
        _terms: &mut Self::Terms,
        _idx: usize,
        _raw: &[u8],
        control: &C,
    ) -> Result<()> {
        // Opaque terms only need bounds checks. The frame reader already polls while
        // reading and checksumming their bytes, and decoding still polls per term.
        control.check(0)
    }

    fn finish_changes<C: Control>(
        self,
        meta: Arc<ChangeCommit>,
        terms: Self::Terms,
        term_count: usize,
        count: usize,
        c: &mut Cur<'a>,
        control: &C,
    ) -> Result<Option<Self::Output>> {
        let Some(entries) = validate_borrowed_entries(meta.seq, term_count, count, c, control)?
        else {
            return Ok(None);
        };
        Ok(Some(RecordView::Changes {
            meta,
            terms,
            entries,
            count: count as u64,
        }))
    }

    fn finish_summary(self, meta: Arc<ChangeCommit>) -> Self::Output {
        RecordView::Summary(meta)
    }

    fn finish_gap(self, from: u64, through: u64) -> Self::Output {
        RecordView::Gap { from, through }
    }
}

fn decode_view_with<'a, C: Control>(
    body: &'a [u8],
    control: &C,
    exact: bool,
) -> Result<Option<RecordView<'a>>> {
    decode_record_with(body, control, ViewRecordSink { exact })
}

fn decode_timestamp_with<'a, C: Control>(
    body: &'a [u8],
    control: &C,
) -> Result<Option<RecordView<'a, ()>>> {
    decode_record_with(body, control, TimestampRecordSink)
}

impl<Terms> RecordView<'_, Terms> {
    fn first(&self) -> u64 {
        match self {
            Self::Changes { meta, .. } | Self::Summary(meta) => meta.seq,
            Self::Gap { from, .. } => *from,
        }
    }
    fn last(&self) -> u64 {
        match self {
            Self::Changes { meta, .. } | Self::Summary(meta) => meta.seq,
            Self::Gap { through, .. } => *through,
        }
    }
    fn timestamp(&self) -> Option<i64> {
        match self {
            Self::Changes { meta, .. } | Self::Summary(meta) => Some(meta.timestamp_ms),
            Self::Gap { .. } => None,
        }
    }
}

impl RecordView<'_> {
    fn emit<C: Control>(
        &self,
        filter: &LogFilter,
        control: &C,
        visit: &mut Visit<'_>,
    ) -> Result<bool> {
        control.check(0)?;
        let Self::Changes {
            meta,
            terms,
            entries,
            count,
        } = self
        else {
            return Ok(true);
        };
        let mut c = Cur { b: entries, i: 0 };
        for _ in 0..*count {
            control.check(0)?;
            let add = c.u8().expect("all change entries were validated") == 1;
            let quad = std::array::from_fn(|_| {
                terms[c.varint().expect("all term references were validated") as usize].clone()
            });
            if filter.matches(&quad) && !visit(meta, add, &quad)? {
                control.check(0)?;
                return Ok(false);
            }
        }
        control.check(0)?;
        Ok(true)
    }
}

impl ReadOnlyLog {
    /// Walk each segment's valid consecutive prefix without retaining the log or
    /// copying its changes. The callback may retain only data it needs for a query.
    fn walk<C: Control>(
        &self,
        maximum: u64,
        control: &C,
        visit: &mut dyn FnMut(usize, u64, &RecordView<'_>) -> Result<bool>,
    ) -> Result<()> {
        self.walk_with(
            maximum,
            control,
            |body, c| decode_view_with(body, c, false),
            visit,
            None,
        )
    }

    fn walk_with<C: Control, Terms>(
        &self,
        maximum: u64,
        control: &C,
        decode: impl for<'a> Fn(&'a [u8], &C) -> Result<Option<RecordView<'a, Terms>>>,
        visit: &mut RecordVisitor<'_, Terms>,
        budget: Option<&MemoryBudget>,
    ) -> Result<()> {
        control.check(0)?;
        for (index, segment) in self.segments.iter().enumerate() {
            control.check(0)?;
            let mut offset = SEG_HEADER as u64;
            let mut previous = None;
            loop {
                // the record drops before its charge
                let mut held = budget.map(MemoryBudget::guard);
                let Some(body) = segment.body_charged(offset, control, held.as_mut())? else {
                    break;
                };
                let Some(record) = decode(&body, control)? else {
                    break;
                };
                if !consecutive(previous, record.first()) {
                    break;
                }
                if record.first() > maximum {
                    break;
                }
                let last = record.last();
                if !visit(index, offset, &record)? {
                    control.check(0)?;
                    return Ok(());
                }
                control.check(0)?;
                previous = Some(last);
                offset = offset
                    .checked_add(8 + body.len() as u64)
                    .ok_or_else(|| Error::Corrupt("history-log offset overflow".into()))?;
            }
        }
        control.check(0)
    }

    pub(super) fn commit_at_time(
        &self,
        ms: i64,
        budget: Option<&MemoryBudget>,
        check: &mut dyn FnMut() -> Result<()>,
    ) -> Result<Option<u64>> {
        let control = FnMutControl::new(check);
        #[cfg(test)]
        open_tests::observe(open_tests::Event::ReadOnlyTimestamp(ms));
        let mut best = None;
        self.walk_with(
            self.head,
            &control,
            decode_timestamp_with,
            &mut |_, _, record| {
                // Match the ordinary index's last recorded commit at or before time;
                // gap records have no timestamp and cannot manufacture a time bound.
                if record.timestamp().is_some_and(|timestamp| timestamp <= ms) {
                    best = Some(record.last());
                }
                Ok(true)
            },
            budget,
        )?;
        Ok(best)
    }
}

fn push_with<C: Control, T>(
    values: &mut Vec<T>,
    value: T,
    control: &C,
    guard: &mut Option<BudgetGuard<'_>>,
) -> Result<()> {
    control.check(0)?;
    if let Some(guard) = guard {
        guard.push(values, value)?;
        return control.check(0);
    }
    if values.len() == values.capacity() {
        values.try_reserve(1).map_err(|_| {
            Error::HistoryUnsupported("history-query metadata allocation was refused".into())
        })?;
    }
    values.push(value);
    control.check(0)
}

#[derive(Clone, Copy)]
struct RecordOffset {
    segment: usize,
    offset: u64,
}

impl ReadOnlyLog {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn scan(
        &self,
        from: u64,
        to: u64,
        filter: &LogFilter,
        descending: bool,
        budget: Option<&MemoryBudget>,
        check: &mut dyn FnMut() -> Result<()>,
        visit: &mut Visit<'_>,
    ) -> Result<Vec<Unrecorded>> {
        let control = FnMutControl::new(check);
        control.check(0)?;
        let to = to.min(self.through);
        if from > to {
            return Ok(Vec::new());
        }
        // These are query-execution temporaries, never retained on the view.
        let mut held = budget.map(MemoryBudget::guard);
        let mut bounds = Vec::new();
        for _ in &self.segments {
            push_with(&mut bounds, None, &control, &mut held)?;
        }
        let mut local_holes = Vec::new();
        let mut reverse = Vec::new();
        let mut stopped = false;
        self.walk_with(
            self.through,
            &control,
            |body, c| decode_view_with(body, c, false),
            &mut |segment, offset, record| {
                bounds[segment] = Some(record.last());
                if record.last() < from || record.first() > to {
                    return Ok(true);
                }
                let reason = match record {
                    RecordView::Summary(_) => Some(UnrecordedReason::Bulk),
                    RecordView::Gap { .. } => Some(UnrecordedReason::Gap),
                    RecordView::Changes { .. } => None,
                };
                if let Some(reason) = reason {
                    push_with(
                        &mut local_holes,
                        (
                            segment,
                            Unrecorded {
                                from: from.max(record.first()),
                                to: to.min(record.last()),
                                reason,
                            },
                        ),
                        &control,
                        &mut held,
                    )?;
                } else if descending {
                    push_with(
                        &mut reverse,
                        RecordOffset { segment, offset },
                        &control,
                        &mut held,
                    )?;
                } else if !stopped && !record.emit(filter, &control, visit)? {
                    stopped = true;
                }
                Ok(true)
            },
            budget,
        )?;
        let mut holes = Vec::new();
        let (mut first, mut last) = (None, None);
        for (index, bound) in bounds.iter().enumerate() {
            control.check(0)?;
            if bound.is_some() {
                if first.is_none() {
                    first = Some(index);
                }
                last = Some(index);
            }
        }
        let (Some(first), Some(last)) = (first, last) else {
            push_with(
                &mut holes,
                Unrecorded {
                    from,
                    to,
                    reason: UnrecordedReason::BeforeLog,
                },
                &control,
                &mut held,
            )?;
            return Ok(holes);
        };
        let oldest = self.segments[first].first;
        let newest = bounds[last].expect("a covered last segment");
        if from < oldest {
            push_with(
                &mut holes,
                Unrecorded {
                    from,
                    to: to.min(oldest - 1),
                    reason: UnrecordedReason::BeforeLog,
                },
                &control,
                &mut held,
            )?;
        }
        if to > newest {
            push_with(
                &mut holes,
                Unrecorded {
                    from: from.max(newest.saturating_add(1)),
                    to,
                    reason: UnrecordedReason::Gap,
                },
                &control,
                &mut held,
            )?;
        }
        let mut previous: Option<u64> = None;
        for (index, bound) in bounds.iter().enumerate() {
            control.check(0)?;
            let Some(end) = bound else {
                continue;
            };
            let start = self.segments[index].first;
            if let Some(prev) = previous
                && let Some(gap) = segment_gap(prev, start, from, to)
            {
                push_with(&mut local_holes, (index, gap), &control, &mut held)?;
            }
            previous = Some(*end);
        }
        let mut stop_segment = None;
        if descending {
            for item in reverse.iter().rev() {
                control.check(0)?;
                let mut record_held = budget.map(MemoryBudget::guard);
                let body = self.segments[item.segment]
                    .body_charged(item.offset, &control, record_held.as_mut())?
                    .ok_or_else(|| {
                        Error::Corrupt("captured history record is no longer valid".into())
                    })?;
                let record = decode_view_with(&body, &control, false)?.ok_or_else(|| {
                    Error::Corrupt("captured history record is no longer valid".into())
                })?;
                if !record.emit(filter, &control, visit)? {
                    stop_segment = Some(item.segment);
                    break;
                }
            }
        }
        for (segment, hole) in local_holes {
            control.check(0)?;
            // Ordinary descending scans stop before collecting older segments'
            // holes once their visitor stops; global boundary holes stay visible.
            if stop_segment.is_none_or(|stop| segment >= stop) {
                push_with(&mut holes, hole, &control, &mut held)?;
            }
        }
        sort_holes_with::<true, _, _>(&mut holes, &control, |h| h.from)?;
        dedup_holes_with::<true, _>(&mut holes, &control)?;
        Ok(holes)
    }
}

impl ReadOnlyLog {
    /// Read complete commit records in ascending order for the existing diff path.
    /// The copied changes belong only to this invocation and are dropped before the
    /// next record is decoded. Missing records are reported with the existing
    /// commit visitor's continuation semantics.
    pub(super) fn commits(
        &self,
        from: u64,
        to: u64,
        check: &mut dyn FnMut() -> Result<()>,
        visit: &mut dyn FnMut(LogCommit) -> Result<bool>,
    ) -> Result<()> {
        let control = FnMutControl::new(check);
        control.check(0)?;
        let to = to.min(self.through);
        if from > to {
            return Ok(());
        }
        let mut next = Some(from);
        let mut stopped = false;
        self.walk(to, &control, &mut |_, _, record| {
            let Some(wanted) = next else {
                stopped = true;
                return Ok(false);
            };
            if record.last() < wanted {
                return Ok(true);
            }
            if record.first() > wanted {
                control.check(0)?;
                visit(LogCommit::Missing)?;
                control.check(0)?;
                stopped = true;
                return Ok(false);
            }
            let item = match record {
                RecordView::Changes { meta, .. } => {
                    let mut changes = Vec::new();
                    record.emit(
                        &LogFilter {
                            keys: [None, None, None, None],
                        },
                        &control,
                        &mut |_, add, quad| {
                            // Arc clones retain exactly this record's term table;
                            // admission precedes any change-vector growth.
                            if changes.len() == changes.capacity() {
                                changes.try_reserve(1).map_err(|_| {
                                    Error::HistoryUnsupported(
                                        "history commit allocation was refused".into(),
                                    )
                                })?;
                            }
                            changes.push((add, quad.clone()));
                            Ok(true)
                        },
                    )?;
                    LogCommit::Changes(meta.clone(), changes)
                }
                RecordView::Summary(meta) => LogCommit::Summary(meta.clone()),
                RecordView::Gap { .. } => LogCommit::Missing,
            };
            next = record.last().checked_add(1);
            control.check(0)?;
            if !visit(item)? || next.is_none_or(|n| n > to) {
                control.check(0)?;
                stopped = true;
                return Ok(false);
            }
            control.check(0)?;
            Ok(true)
        })?;
        if !stopped && next.is_some_and(|n| n <= to) {
            control.check(0)?;
            visit(LogCommit::Missing)?;
        }
        control.check(0)
    }
}

impl ChangeLog {
    pub(super) fn require_writable(&self) -> Result<()> {
        if self.readonly.is_some() {
            return Err(Error::HistoryUnsupported(
                "a retained-origin history attachment is read-only".into(),
            ));
        }
        Ok(())
    }

    /// Capture only the owning branch's descriptors. Settings have already been
    /// decoded under the same preparation allowance by the origin resolver.
    pub(crate) fn capture_read_only(
        root: &Path,
        dataset: uuid::Uuid,
        through: u64,
        head: u64,
        limits: LogLimits,
        settings: ChangeLogSettings,
        budget: &mut ColdBudget<'_>,
    ) -> Result<Loaded<Arc<Self>>> {
        let start = budget.used();
        let reader = ReadOnlyLog::capture(root, dataset, through, head, budget)?;
        let envelope = std::mem::size_of::<Self>() as u64 + 64;
        if let Err(error) = budget.charge(envelope) {
            drop(reader.value);
            budget.release(reader.charge);
            return Err(error);
        }
        let value = Self::new(
            dataset,
            None,
            limits,
            settings,
            Inner::empty(),
            Some(reader.value),
            None,
        );
        value.background.store(false, Ordering::Relaxed);
        Ok(Loaded {
            value,
            charge: budget.used() - start,
        })
    }
}

impl ReadOnlyLog {
    pub(super) fn coverage(&self) -> Result<(Option<u64>, Option<u64>)> {
        let (mut first, mut last) = (None, None);
        self.walk(self.through, &Unlimited, &mut |_, _, record| {
            first.get_or_insert(record.first());
            last = Some(record.last().min(self.through));
            Ok(true)
        })?;
        Ok((first, last))
    }
}

/// Where a read-only log's paged history read resumes (item 829).
#[derive(Default)]
pub(super) struct RoCursor {
    /// oldest first: the segment, the offset of the next record and the last commit
    /// read in that segment
    seg: usize,
    offset: Option<u64>,
    previous: Option<u64>,
    /// newest first: the offsets of the records left in the segment being read, and
    /// the segment read before it (`None` before the first)
    rev: Vec<RecordOffset>,
    rev_seg: Option<usize>,
}

impl RoCursor {
    /// What the cursor keeps allocated between pages.
    pub(super) fn kept_bytes(&self) -> u64 {
        (self.rev.capacity() * std::mem::size_of::<RecordOffset>()) as u64
    }
}

impl ReadOnlyLog {
    /// Read and decode the record at `offset` of `segment`, admitting its body and its
    /// decoded form before each is allocated.
    fn read_admitted<C: Control>(
        &self,
        segment: usize,
        offset: u64,
        control: &C,
        held: &super::pager::Held<'_, '_>,
    ) -> Result<Option<Vec<u8>>> {
        let Some(body) =
            self.segments[segment].body_at_admitted(offset, control, &mut |b| held.record(b))?
        else {
            return Ok(None);
        };
        let Some(f) = footprint_with(&body, control)? else {
            return Ok(None);
        };
        held.record(body.capacity() as u64 + f.meta + f.terms)?;
        control.check(0)?;
        Ok(Some(body))
    }

    /// One page of a paged history read of commits `from` through `to`: the records
    /// whose changes `visit` takes, resuming where `cur` stopped, until `visit` stops
    /// or the page holds `budget` changes before a record is read or a segment is
    /// walked. A commit is one record (see `append_pending`), so stopping before a
    /// record never splits a commit. Returns whether the range was read to its end.
    /// The prefix of each segment that is read follows the rules of
    /// [`ReadOnlyLog::walk`]. Newest first, the offsets of one segment's records are
    /// kept, admitted as they grow, and read back from the newest.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn page(
        &self,
        cur: &mut RoCursor,
        from: u64,
        to: u64,
        filter: &LogFilter,
        descending: bool,
        budget: usize,
        check: &mut dyn FnMut() -> Result<()>,
        held: &super::pager::Held<'_, '_>,
        visit: &mut Visit<'_>,
    ) -> Result<bool> {
        let control = FnMutControl::new(check);
        control.check(0)?;
        let to = to.min(self.through);
        if from > to {
            return Ok(true);
        }
        let damaged = || Error::Corrupt("captured history record is no longer valid".into());
        if !descending {
            while cur.seg < self.segments.len() {
                control.check(0)?;
                if self.segments[cur.seg].first > to {
                    return Ok(true);
                }
                let mut offset = cur.offset.unwrap_or(SEG_HEADER as u64);
                loop {
                    if held.len.get() >= budget {
                        cur.offset = Some(offset);
                        return Ok(false);
                    }
                    let Some(body) = self.read_admitted(cur.seg, offset, &control, held)? else {
                        break;
                    };
                    let Some(record) = decode_view_with(&body, &control, true)? else {
                        break;
                    };
                    if !consecutive(cur.previous, record.first()) || record.first() > self.through {
                        break;
                    }
                    if record.first() > to {
                        drop(record);
                        drop(body);
                        held.record(0)?;
                        return Ok(true);
                    }
                    if record.last() >= from
                        && matches!(record, RecordView::Changes { .. })
                        && !record.emit(filter, &control, visit)?
                    {
                        cur.offset = Some(offset);
                        return Ok(false);
                    }
                    let covered_to = record.last() >= to;
                    cur.previous = Some(record.last());
                    offset = offset
                        .checked_add(8 + body.len() as u64)
                        .ok_or_else(|| Error::Corrupt("history-log offset overflow".into()))?;
                    drop(record);
                    drop(body);
                    held.record(0)?;
                    if covered_to {
                        return Ok(true);
                    }
                }
                held.record(0)?;
                cur.seg += 1;
                cur.offset = None;
                cur.previous = None;
            }
            return Ok(true);
        }
        loop {
            if let Some(item) = cur.rev.pop() {
                if held.len.get() >= budget {
                    cur.rev.push(item);
                    return Ok(false);
                }
                let body = self
                    .read_admitted(item.segment, item.offset, &control, held)?
                    .ok_or_else(damaged)?;
                let record = decode_view_with(&body, &control, true)?.ok_or_else(damaged)?;
                let more = record.emit(filter, &control, visit)?;
                drop(record);
                drop(body);
                held.record(0)?;
                if !more {
                    // a change of this record may be left: read it again next time
                    cur.rev.push(item);
                    return Ok(false);
                }
                continue;
            }
            let next = cur.rev_seg.unwrap_or(self.segments.len());
            if next == 0 {
                return Ok(true);
            }
            // a full page stops before it walks the next segment
            if held.len.get() >= budget {
                return Ok(false);
            }
            control.check(0)?;
            let segment = next - 1;
            cur.rev_seg = Some(segment);
            if self.segments[segment].first > to {
                continue;
            }
            let mut offset = SEG_HEADER as u64;
            let mut previous = None;
            while let Some(record) = self.segments[segment].structure(offset, &control)? {
                if !consecutive(previous, record.first) || record.first > to {
                    break;
                }
                if record.last >= from && record.changes {
                    if cur.rev.len() == cur.rev.capacity() {
                        // a reallocation holds the old offsets beside the new ones
                        let size = std::mem::size_of::<RecordOffset>() as u64;
                        let old = cur.rev.capacity() as u64 * size;
                        let more = cur.rev.capacity().max(16);
                        let new = old + more as u64 * size;
                        held.kept(old + new)?;
                        cur.rev.try_reserve_exact(more).map_err(|_| {
                            Error::HistoryUnsupported(
                                "history offset allocation was refused".into(),
                            )
                        })?;
                        held.kept(new)?;
                    }
                    cur.rev.push(RecordOffset { segment, offset });
                }
                previous = Some(record.last);
                offset = record.next;
                if record.last >= to {
                    break;
                }
            }
            held.record(0)?;
        }
    }
}

#[test]
fn captured_and_writable_logs_stop_at_the_same_prefix_across_rename() {
    let id = uuid::Uuid::new_v4();
    let mut good = seg_header(id).to_vec();
    good.extend(encode(&Record::Gap {
        from: 1,
        through: 3,
    }));
    let frame = |from| encode(&Record::Gap { from, through: 7 });
    let mut damaged = frame(4);
    damaged[4] ^= 1;
    for tail in [frame(5), damaged, frame(4)[..9].to_vec(), vec![255; 8]] {
        let dir = tempfile::tempdir().unwrap();
        let logs = dir.path().join(CHANGES_DIR);
        std::fs::create_dir(&logs).unwrap();
        let path = logs.join(seg_name(1));
        let mut bytes = good.clone();
        bytes.extend(tail);
        std::fs::write(&path, &bytes).unwrap();
        let (records, extent) = scan_bytes(&bytes);
        assert_eq!(extent, good.len());
        let options = crate::history::HistoryOptions::default();
        let mut budget = ColdBudget::new(crate::history::ReadLimit {
            options: &options,
            memory: Some(1 << 20),
            held: 0,
        })
        .unwrap();
        let captured = ReadOnlyLog::capture(dir.path(), id, 7, 7, &mut budget).unwrap();
        let expected = (Some(1), Some(records.last().unwrap().0.last()));
        assert_eq!(captured.value.coverage().unwrap(), expected);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        assert_eq!(std::fs::read_dir(&logs).unwrap().count(), 1);
        std::fs::rename(&path, logs.join("previous")).unwrap();
        std::fs::write(&path, seg_header(id)).unwrap();
        assert_eq!(captured.value.coverage().unwrap(), expected);
    }
}
