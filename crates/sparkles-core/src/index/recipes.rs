//! Derived, sparse splice plans. A bucket ends at the corresponding seed
//! block's high fence, except that the last bucket extends to infinity.
//! A span references either contiguous seed rows or one canonical run row.
//! Lookups binary search the spans and never replay operations.
use super::*;
use crate::budgeted::BudgetControl;
use crate::format6::{
    bad,
    mappings::Metadata,
    runs::{Layout, MAX_RUNS, Mapped},
};

const SEED: u8 = u8::MAX;
struct Span {
    start: u32,
    from: u32,
    source: u8,
}
// Matching row intervals are necessary even for shared run files. The
// array retains each run's position because spans refer to those slots.
#[derive(PartialEq, Eq, Hash)]
struct BucketKey {
    seed: ([ranges::Stamp; 3], usize),
    shift: u8,
    perm: Perm,
    runs: [Option<(u64, usize, usize)>; MAX_RUNS],
}
type Plans = std::collections::HashMap<BucketKey, std::sync::Weak<Bucket>>;
static PLANS: std::sync::LazyLock<parking_lot::Mutex<Plans>> =
    std::sync::LazyLock::new(Default::default);
struct Bucket {
    spans: Vec<Span>,
    fences: Vec<Key>,
    last: Vec<Key>,
    rows: usize,
}
struct Output {
    seed: usize,
    start: usize,
    rows: usize,
    plan: Option<Arc<Bucket>>,
}
pub(super) struct View {
    seed: PermIndex,
    runs: Vec<Arc<Mapped>>,
    outputs: Vec<Output>,
    charge: Metadata,
}

impl View {
    pub(super) fn resident_bytes(&self) -> u64 {
        self.charge
            .bytes()
            .saturating_add(self.seed.resident_bytes())
    }

    pub(super) fn validate_ids(
        &self,
        labels: &crate::vocab::VocabIds,
        virtual_gspo: bool,
        vocab: Option<&Arc<crate::vocab::Vocab>>,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        for run in &self.runs {
            if let Some(v) = vocab
                && {
                    let (prior, default_only) = &*run.validated.lock();
                    (!virtual_gspo || *default_only)
                        && prior.upgrade().is_some_and(|p| Arc::ptr_eq(&p, v))
                }
            {
                continue;
            }
            for row in 0..run.descriptor.len() {
                if row.is_multiple_of(4096) {
                    check()?;
                }
                for (pos, word) in run.key(Perm::Spo, row as u32).into_iter().enumerate() {
                    if virtual_gspo && pos == 3 && word != Id::DEFAULT_GRAPH.0 {
                        return Err(bad("named graph in virtual GSPO run"));
                    }
                    if let Some(reason) =
                        crate::check::id_problem(Id(word), pos, Some(labels), None)
                    {
                        return Err(bad(&reason));
                    }
                }
            }
            if let Some(v) = vocab {
                *run.validated.lock() = (Arc::downgrade(v), virtual_gspo);
            }
        }
        Ok(())
    }
    pub(super) fn disk_bytes(&self) -> u64 {
        self.seed.disk_bytes()
            + if self.seed.perm == Perm::Spo {
                self.runs.iter().map(|r| r.descriptor.file.bytes).sum()
            } else {
                0
            }
    }

    pub(super) fn column(
        &self,
        b: usize,
        c: usize,
        segment: Option<usize>,
        hint: bool,
    ) -> Result<Col> {
        self.splice(
            b,
            c,
            segment,
            || Ok(()),
            |block, part| match part {
                Some(s) => self.seed.decode_segment(block, c, s, hint),
                None => self.seed.decode_col_hinted(block, c, hint),
            },
        )
    }

    pub(super) fn segment_with<C: crate::budgeted::Control>(
        &self,
        b: usize,
        c: usize,
        segment: usize,
        scratch: &mut Vec<u8>,
        limit: &C,
        admitted: u64,
    ) -> Result<Col> {
        let check = || limit.check(admitted);
        let seed = &self.seed;
        self.splice(b, c, Some(segment), check, |block, part| {
            check()?;
            let s = part.expect("segment decode");
            let mapping = seed.mapping(block)?;
            let frame = seed.bounded_frame(&mapping, block, c, s, check)?;
            let (start, end) = seed.segment_rows(block, s);
            let col = decode_point_column_with(frame, end - start, scratch, limit, admitted)?;
            crate::ioacct::column_decoded(seed.perm, end - start, frame.len());
            seed.restore_column(col)
        })
    }

    fn splice(
        &self,
        b: usize,
        c: usize,
        segment: Option<usize>,
        check: impl Fn() -> Result<()>,
        mut decode: impl FnMut(usize, Option<usize>) -> Result<Col>,
    ) -> Result<Col> {
        check()?;
        let output = &self.outputs[b];
        let seed = &self.seed;
        let Some(plan) = &output.plan else {
            return decode(output.seed, segment);
        };
        let width = seed.segs.seg_rows;
        let (start, end) = match segment {
            Some(s) => (s * width, ((s + 1) * width).min(output.rows)),
            None => (0, output.rows),
        };
        let mut out = Vec::with_capacity(end - start);
        let mut at = output.start + start;
        let end = output.start + end;
        let mut i = plan.spans.partition_point(|p| p.start as usize <= at) - 1;
        let mut decoded: Option<(usize, Col)> = None;
        while at < end {
            if i.is_multiple_of(256) {
                check()?;
            }
            let span = &plan.spans[i];
            let to = plan
                .spans
                .get(i + 1)
                .map_or(end, |s| end.min(s.start as usize));
            if span.source == SEED {
                let mut from = span.from as usize + (at - span.start as usize);
                while at < to {
                    let s = from / width;
                    if decoded.as_ref().is_none_or(|(old, _)| *old != s) {
                        decoded = Some((s, decode(output.seed, Some(s))?));
                    }
                    let n = (to - at).min(width - from % width);
                    out.extend_from_slice(
                        &decoded.as_ref().unwrap().1[from % width..from % width + n],
                    );
                    at += n;
                    from += n;
                }
            } else {
                out.push(self.runs[span.source as usize].key(seed.perm, span.from)[c]);
                at += 1;
            }
            i += 1;
        }
        check()?;
        Ok(out.into())
    }
}

impl Bucket {
    fn push(&mut self, key: Key, source: u8, from: u32, width: usize) {
        if self.rows.is_multiple_of(width) {
            self.fences.push(key);
        }
        if self.rows.is_multiple_of(BLOCK_ROWS) {
            self.last.push(key);
        }
        *self.last.last_mut().unwrap() = key;
        if source != SEED
            || self
                .spans
                .last()
                .is_none_or(|p| p.source != SEED || p.from + self.rows as u32 - p.start != from)
        {
            self.spans.push(Span {
                start: self.rows as u32,
                from,
                source,
            });
        }
        self.rows += 1;
    }
}

// The four decoded columns and up to ten LZ4 bytes per row fit the
// workspace checked by open. Never leave its scratch in the reader thread.
fn seed_block(
    seed: &PermIndex,
    b: usize,
    scratch: &mut Vec<u8>,
    check: impl Fn() -> Result<()>,
) -> Result<Block> {
    let mapping = seed.mapping(b)?;
    let rows = seed.blocks[b].rows as usize;
    let mut cols = std::array::from_fn(|_| empty_col());
    for (c, col) in cols.iter_mut().enumerate() {
        check()?;
        let (start, len) = seed.column_span(b, seed.physical_column(c));
        let bytes = mapping
            .get(start..start + len)
            .ok_or_else(|| bad("seed column bounds"))?;
        *col = seed.decode_block_column_with(b, c, bytes, |frame, out| {
            check()?;
            if bp128::tagged(frame) {
                bp128::decode(frame, out)
            } else {
                decode_frame_with_scratch(frame, out, scratch)
            }
        })?;
        crate::ioacct::column_decoded(seed.perm, rows, len);
    }
    Ok(Block { cols, rows })
}

// Walk in cut order on equal keys. The first operation is checked against
// the actual seed and every subsequent one against the previous result.
fn derive(
    seed: &PermIndex,
    b: usize,
    runs: &[Arc<Mapped>],
    mut cursor: [usize; MAX_RUNS],
    stop: [usize; MAX_RUNS],
    scratch: &mut Vec<u8>,
    check: impl Fn() -> Result<()>,
) -> Result<Bucket> {
    let block = if seed.blocks.is_empty() {
        None
    } else {
        Some(seed_block(seed, b, scratch, &check)?)
    };
    let mut row = 0;
    let mut result = Bucket {
        spans: vec![],
        fences: vec![],
        last: vec![],
        rows: 0,
    };
    let width = seed.segs.seg_rows;
    let head = |i: usize, n: usize| {
        (n < stop[i]).then(|| {
            let pos = runs[i].ordinal(seed.perm, n);
            (runs[i].key(seed.perm, pos), pos)
        })
    };
    let mut heads: [_; MAX_RUNS] = std::array::from_fn(|i| head(i, cursor[i]));
    while let Some(key) = heads.iter().flatten().map(|(k, _)| *k).min() {
        check()?;
        let mut active = None;
        if let Some(base) = &block {
            while row < base.len() && base.key(row) < key {
                result.push(base.key(row), SEED, row as u32, width);
                row += 1;
            }
            if row < base.len() && base.key(row) == key {
                active = Some((SEED, row as u32));
                row += 1;
            }
        }
        for (i, slot) in heads.iter_mut().enumerate() {
            if let Some((k, pos)) = *slot
                && k == key
            {
                let insert = runs[i].insert(pos);
                if insert == active.is_some() {
                    return Err(bad("illegal run state transition"));
                }
                active = insert.then_some((i as u8, pos));
                cursor[i] += 1;
                *slot = head(i, cursor[i]);
            }
        }
        if let Some((source, pos)) = active {
            result.push(key, source, pos, width);
        }
    }
    if let Some(base) = block {
        while row < base.len() {
            result.push(base.key(row), SEED, row as u32, width);
            row += 1;
        }
    }
    Ok(result)
}

pub(super) fn open<C: BudgetControl>(
    dir: &Path,
    seed: PermIndex,
    layout: &Layout,
    control: &mut C,
) -> Result<PermIndex> {
    if seed.has_cold_ranges() {
        return Err(bad("immutable runs require a local seed"));
    }
    let perm = seed.perm;
    let mut runs = Vec::new();
    let mut expected = seed.rows;
    let mut edits = 0u64;
    for r in &layout.runs {
        expected = expected
            .checked_sub(r.deletes.into())
            .and_then(|n| n.checked_add(r.inserts.into()))
            .ok_or_else(|| bad("run counts"))?;
        edits += r.len() as u64;
        runs.push(Mapped::open(dir, layout.seed, r, || control.check(0))?);
    }
    let mut charge = Metadata::default();
    let width = seed.segs.seg_rows;
    let bound = (seed.blocks.len() as u64 + 1)
        .saturating_mul(1024 + 160 * (BLOCK_ROWS / width) as u64)
        .saturating_add(edits.saturating_mul(128));
    charge.reserve(bound)?;
    control.charge(bound)?;
    let workspace = (BLOCK_ROWS * 64) as u64;
    control.check(workspace)?;
    let mut scratch = Vec::new();
    let mut outputs = Vec::new();
    let mut blocks = Vec::new();
    let mut segs = Segments::empty();
    segs.seg_rows = width;
    let mut bytes = vec![0; SEG_HEADER];
    let mut rows = 0u64;
    let mut cursor = [0usize; MAX_RUNS];
    for b in 0..seed.blocks.len().max(1) {
        control.check(0)?;
        let mut stop = cursor;
        for (i, r) in runs.iter().enumerate() {
            let n = r.descriptor.len();
            stop[i] = if b + 1 >= seed.blocks.len() {
                n
            } else {
                cursor[i]
                    + partition(n - cursor[i], |j| {
                        r.key(perm, r.ordinal(perm, cursor[i] + j)) <= seed.blocks[b].last
                    })
            };
        }
        let plan = if cursor == stop {
            None
        } else {
            let key = (!seed.blocks.is_empty())
                .then(|| seed.seed_identity(b))
                .flatten()
                .map(|id| BucketKey {
                    seed: id,
                    shift: seed.shift,
                    perm,
                    runs: std::array::from_fn(|i| {
                        (cursor[i] != stop[i]).then(|| (runs[i].uid, cursor[i], stop[i]))
                    }),
                });
            let cached = key.as_ref().and_then(|k| PLANS.lock().get(k)?.upgrade());
            if let Some(plan) = cached {
                Some(plan)
            } else {
                let plan = Arc::new(derive(&seed, b, &runs, cursor, stop, &mut scratch, || {
                    control.check(workspace)
                })?);
                if let Some(key) = key {
                    let mut plans = PLANS.lock();
                    if plans.len() >= plans.capacity() {
                        plans.retain(|_, v| v.strong_count() != 0);
                    }
                    plans.insert(key, Arc::downgrade(&plan));
                }
                Some(plan)
            }
        };
        cursor = stop;
        let count = plan
            .as_ref()
            .map_or_else(|| seed.blocks[b].rows as usize, |p| p.rows);
        for start in (0..count).step_by(BLOCK_ROWS) {
            let n = (count - start).min(BLOCK_ROWS);
            let fence = |s: usize| {
                plan.as_ref()
                    .map_or_else(|| seed.segment_first(b, s), |p| p.fences[start / width + s])
            };
            segs.start.push((bytes.len() - SEG_HEADER) / SEG_ENTRY);
            for s in 0..n.div_ceil(width) {
                for word in fence(s) {
                    bytes.extend_from_slice(&word.to_le_bytes());
                }
                bytes.extend_from_slice(&[0; 16]);
            }
            let last = plan
                .as_ref()
                .map_or_else(|| seed.blocks[b].last, |p| p.last[start / BLOCK_ROWS]);
            blocks.push(BlockMeta {
                first: fence(0),
                last,
                rows: n as u32,
                row_start: rows,
                offset: 0,
                col_len: [0; 4],
            });
            rows = rows
                .checked_add(n as u64)
                .ok_or_else(|| bad("logical row overflow"))?;
            outputs.push(Output {
                seed: b,
                start,
                rows: n,
                plan: plan.clone(),
            });
        }
    }
    // Release the decode workspace before charging the retained counters.
    drop(scratch);
    if rows != expected {
        return Err(bad("logical run rows"));
    }
    segs.start.push((bytes.len() - SEG_HEADER) / SEG_ENTRY);
    segs.map = Bytes::Vec(bytes);
    segs.hinted = control.filled(blocks.len().div_ceil(64))?;
    segs.sparse_reads = control.filled(blocks.len())?;
    Ok(PermIndex {
        perm,
        rows,
        uid: next_uid(),
        shift: 0,
        ranges: seed.ranges.clone(),
        data: None,
        blocks: Arc::new(blocks),
        segs: Arc::new(segs),
        graph: None,
        layer: Some(Arc::new(View {
            seed,
            runs,
            outputs,
            charge,
        })),
    })
}
