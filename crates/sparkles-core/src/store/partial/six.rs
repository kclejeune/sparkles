//! A range and a vocabulary partition are independent units of ownership.
//! Only the delta is sorted. Existing labels never move in a partial build.
use super::*;
use crate::budgeted::Unlimited;
use crate::format6::{
    Directory, File as Descriptor, Partition, Range, bad, key_hex,
    writer::{Build, binary_stats, sidecar, targets},
};
use crate::history::{HistoryOptions, ReadControl, ReadLimit};
use crate::store::cold::ColdBudget;
use crate::vocab::{FSST_CODING, VocabRank};
use std::{
    cell::{Cell, RefCell},
    fs,
    io::Write,
    ops::Bound::{Excluded, Included, Unbounded},
};

pub(super) struct Placement {
    rank: u64,
    pub(super) id: Id,
}

const END: u64 = 1 << 60;

// The tail can cross the last grid point partway through a batch.
fn allocate(mut left: u64, right: u64, g: u8, mut count: u64, mut emit: impl FnMut(u64)) -> bool {
    if left >= right || right > END || count >= right - left {
        return false;
    }
    // Operands are at most 2^60. Products are bounded by the gap and
    // even the sentinel plus a step is representable in u64.
    let step = 1u64 << g;
    if right == END && left.is_multiple_of(step) {
        while count > 0 && left + step < END {
            left += step;
            emit(left);
            count -= 1;
        }
    }
    if count == 0 {
        return true;
    }
    let stride = ((right - left - 1) / count).min(256);
    if stride == 0 {
        return false;
    }
    let from_right =
        left == 0 || (right != END && left.is_multiple_of(step) && !right.is_multiple_of(step));
    for i in 0..count {
        emit(if from_right {
            right - (count - i) * stride
        } else {
            left + (i + 1) * stride
        });
    }
    true
}

pub(super) fn place(
    v: &Vocab,
    g: u8,
    entries: &[(Vec<u8>, Id)],
    check: &dyn Fn() -> Result<()>,
) -> Result<Option<Vec<Placement>>> {
    let mut result = Vec::with_capacity(entries.len());
    let mut start = 0;
    while start < entries.len() {
        check()?;
        let Err(at) = v.find(&entries[start].0) else {
            return Err(bad("delta term already present"));
        };
        let mut end = start + 1;
        while end < entries.len() && v.find(&entries[end].0) == Err(at) {
            if end.is_multiple_of(4096) {
                check()?;
            }
            end += 1;
        }
        let left = if at == 0 {
            0
        } else {
            v.id_for_rank(VocabRank(at - 1)).payload()
        };
        let right = v.id_at(VocabRank(at)).map_or(END, Id::payload);
        if !allocate(left, right, g, (end - start) as u64, |n| {
            result.push(Placement {
                rank: at + result.len() as u64,
                id: Id::new(id::Tag::Vocab, n),
            })
        }) {
            return Ok(None);
        }
        start = end;
    }
    Ok(Some(result))
}

/// The fixed buffers of the phase that writes vocabulary partitions, then permutation
/// ranges, one writer at a time: the file buffers, the FSST samples, the FSST batch's
/// entries and first block buffers, and two decoded blocks. The buffers that grow with
/// the keys are charged by [`Members::hold`].
const OUTPUT_BYTES: u64 = 12 << 20;
/// The directory entry, open handles and fences of one partition or range, in the old
/// and the new generation.
const MEMBER_BYTES: u64 = 4 << 10;

/// The memory of a partial compaction under the build's budget. State that lives to the
/// end is charged to `standing`. The phases run one after another, and each holds its
/// own lease while it does. A refused charge is [`Error::BudgetExceeded`], which sends
/// the caller to the full build.
struct Working {
    limit: Option<u64>,
    pool: ParentHandle,
    standing: MemoryLease,
}

impl Working {
    fn new(opts: &crate::builder::BuildOptions, old: &Directory) -> Result<Self> {
        let pool = partial_pool_for(opts);
        let mut work = Working {
            limit: opts.memory_budget,
            standing: pool.reserve(0).expect("zero-byte reservation"),
            pool,
        };
        let ranges: usize = Perm::ALL
            .iter()
            .map(|p| old.permutations.get(*p).len())
            .sum();
        let members = (old.partitions.len() + ranges) as u64;
        work.standing
            .try_admit(members.saturating_mul(MEMBER_BYTES))?;
        Ok(work)
    }

    fn lease(&self, bytes: u64) -> Result<MemoryLease> {
        let mut lease = self.pool.reserve(0).expect("zero-byte reservation");
        lease.try_admit(bytes)?;
        Ok(lease)
    }

    /// Suffixes an FSST partition collects before it codes them.
    fn fsst_batch(&self) -> usize {
        self.limit.map_or(usize::MAX, |limit| {
            usize::try_from(limit / 32)
                .unwrap_or(usize::MAX)
                .clamp(1 << 20, 64 << 20)
        })
    }

    fn output(&self) -> u64 {
        // a batch of short keys with the room its growth takes, and its coding
        OUTPUT_BYTES + (3 + FSST_CODING) * self.fsst_batch().min(64 << 20) as u64
    }

    fn stats(&self) -> u64 {
        // Slightly more than the share that `incremental_pool_for` grants.
        StatsScratch::within(self.limit).bytes() + self.limit.map_or(0, |limit| limit / 5)
    }

    fn reifiers(&self, g: &Generation) -> u64 {
        crate::reifiers::working_bytes(self.limit)
            .saturating_add(g.perm(Perm::Pos).resident_bytes())
    }

    /// The rows sealed into a run and those of the two runs merged to make room for it,
    /// with the ordinals that order them.
    fn runs(layout: &crate::format6::runs::Layout, delta: usize) -> u64 {
        let merged: usize = if layout.runs.len() == crate::format6::runs::MAX_RUNS {
            layout.runs[..2].iter().map(|r| r.len()).sum()
        } else {
            0
        };
        (delta + merged) as u64 * 64
    }
}

/// What the phase that writes the members holds, and the part of it that the new
/// directory keeps.
struct Members {
    output: MemoryLease,
    kept: MemoryLease,
}

impl Members {
    /// Charge the phase for `bytes` of buffers besides [`OUTPUT_BYTES`]. The charge does
    /// not fall before the phase ends.
    fn hold(&mut self, bytes: u64) -> Result<()> {
        let more = OUTPUT_BYTES
            .saturating_add(bytes)
            .saturating_sub(self.output.bytes());
        self.output.try_admit(more)
    }
}

/// Charges the allocations of a member reader to a lease before the reader makes them.
struct Credit<'a> {
    lease: RefCell<&'a mut MemoryLease>,
    /// what the lease held before
    held: u64,
    refused: Cell<Option<crate::Budget>>,
    interrupt: &'a dyn Fn() -> Result<()>,
}

impl ReadControl for Credit<'_> {
    fn check_read(&self) -> Result<()> {
        (self.interrupt)()
    }

    fn admit_read_bytes(&self, bytes: u64) -> Result<()> {
        let mut lease = self.lease.borrow_mut();
        let more = bytes.saturating_sub(lease.bytes() - self.held);
        lease.try_admit(more).inspect_err(|e| {
            if let Error::BudgetExceeded(budget) = e {
                self.refused.set(Some(*budget));
            }
        })
    }

    fn sync_read_bytes(&self, bytes: u64) {
        let mut lease = self.lease.borrow_mut();
        let less = (lease.bytes() - self.held).saturating_sub(bytes);
        lease.release_some(less);
    }

    fn temporary(&self, memory_bytes: u64) -> Result<crate::access::Preparation> {
        HistoryOptions::default().temporary(memory_bytes)
    }
}

/// Run `open`, charging `lease` for what it allocates and leaving the charge of what it
/// returns. A reader can go on without an optional structure that its budget refuses.
/// Here every refusal is an error, since the full build is the better fallback.
fn open_charged<T>(
    lease: &mut MemoryLease,
    interrupt: &dyn Fn() -> Result<()>,
    open: impl FnOnce(&mut ColdBudget<'_>) -> Result<T>,
) -> Result<T> {
    let credit = Credit {
        held: lease.bytes(),
        lease: RefCell::new(lease),
        refused: Cell::new(None),
        interrupt,
    };
    let mut budget = ColdBudget::new(ReadLimit {
        options: &credit,
        memory: None,
        held: 0,
    })?;
    let value = open(&mut budget)?;
    credit.sync_read_bytes(budget.used());
    match credit.refused.get() {
        Some(budget) => Err(Error::BudgetExceeded(budget)),
        None => Ok(value),
    }
}

/// Open the new vocabulary, charging `lease` when the build has a limit.
fn open_vocabulary(
    dir: &Path,
    d: &Directory,
    work: &mut Working,
    interrupt: &dyn Fn() -> Result<()>,
) -> Result<Vocab> {
    if work.limit.is_none() {
        return Ok(Vocab::open_partitioned(dir, d, &mut Unlimited)?.value);
    }
    // The open compares the two fences of one partition at a time: the keys, a decode
    // buffer and their hexadecimal forms.
    let fences = d.partitions.iter().map(fence_bytes).max().unwrap_or(0);
    let _fences = work.lease(2 * fences)?;
    open_charged(&mut work.standing, interrupt, |budget| {
        Ok(Vocab::open_partitioned(dir, d, budget)?.value)
    })
}

/// The bytes of a partition's first and last key as the directory holds them.
fn fence_bytes(p: &Partition) -> u64 {
    (p.first.len() + p.last.len()) as u64
}

struct Candidate<'a> {
    build: Build<'a>,
    uuid: uuid::Uuid,
    source: &'a Path,
    store: &'a Store,
    fsst_batch: usize,
    members: &'a RefCell<Members>,
}
impl Candidate<'_> {
    fn hold(&self, bytes: u64) -> Result<()> {
        self.members.borrow_mut().hold(bytes)
    }

    fn keep(&self, bytes: u64) -> Result<()> {
        self.members.borrow_mut().kept.try_admit(bytes)
    }

    // Seal the translated delta against the prior logical generation. The
    // metadata and every derived sidecar below use that same net edit.
    fn flush(
        &self,
        old: &Directory,
        snap: &Snapshot,
        mut layout: crate::format6::runs::Layout,
    ) -> Result<crate::format6::runs::Layout> {
        use crate::format6::runs::{self, Mapped};
        let b = &self.build;
        let mut rows = Vec::with_capacity(snap.delta.inserts() + snap.delta.deletes());
        for (set, op) in [(&snap.delta.ins, true), (&snap.delta.del, false)] {
            for (i, key) in set[Perm::Spo.index()]
                .values([0; 4], [u64::MAX; 4])
                .enumerate()
            {
                if i.is_multiple_of(4096) {
                    (b.interrupt)()?;
                }
                rows.push((key, op));
            }
        }
        rows.sort_unstable_by_key(|row| row.0);
        if !rows.is_empty() && layout.runs.len() == runs::MAX_RUNS {
            let a = Mapped::open(self.source, layout.seed, &layout.runs[0], b.interrupt)?;
            let z = Mapped::open(self.source, layout.seed, &layout.runs[1], b.interrupt)?;
            let merged = runs::consolidate(&a, &z, b.interrupt)?;
            layout.runs.drain(..2);
            if !merged.is_empty() {
                layout.runs.insert(
                    0,
                    runs::write(
                        b,
                        layout.seed,
                        a.descriptor.first,
                        z.descriptor.last,
                        &merged,
                    )?,
                );
            }
        }
        for r in &layout.runs {
            if old.layout.as_ref().is_some_and(|l| l.runs.contains(r)) {
                self.link(&r.owner.stem("run"), "bin", &r.file)?;
            }
        }
        layout.cut = layout
            .cut
            .checked_add(1)
            .ok_or_else(|| bad("run cut overflow"))?;
        if !rows.is_empty() {
            layout
                .runs
                .push(runs::write(b, layout.seed, layout.cut, layout.cut, &rows)?);
        }
        for p in Perm::ALL {
            for range in old.permutations.get(p) {
                let stem = range.owner.stem(p.name());
                for (ext, f) in [
                    ("dat", &range.dat),
                    ("seg", &range.seg),
                    ("meta", &range.meta),
                ] {
                    self.link(&stem, ext, f)?;
                }
            }
        }
        Ok(layout)
    }

    fn link(&self, stem: &str, ext: &str, file: &Descriptor) -> Result<()> {
        if self.store.is_branch() {
            self.store
                .with_sidecar_write_fence(|_| self.link_fenced(stem, ext, file))?
                .ok_or(Error::Cancelled)
        } else {
            self.link_fenced(stem, ext, file)
        }
    }

    fn link_fenced(&self, stem: &str, ext: &str, file: &Descriptor) -> Result<()> {
        (self.build.interrupt)()?;
        let from = self.source.join(stem).with_extension(ext);
        let to = self.build.dir.join(stem).with_extension(ext);
        let info = from.symlink_metadata()?;
        if !info.is_file() || info.len() != file.bytes {
            return Err(bad("invalid reuse source"));
        }
        if fs::hard_link(&from, &to).is_err() {
            // Never truncate a preexisting target, even on an unsupported filesystem.
            let mut output = File::create_new(&to)?;
            std::io::copy(&mut File::open(&from)?, &mut output)?;
            output.sync_all()?;
            if Descriptor::read(&to, self.build.interrupt)? != *file {
                return Err(bad("copied member digest"));
            }
        }
        Ok(())
    }

    fn partitions(
        &self,
        old: &Directory,
        v: &Vocab,
        extension: Option<&Extension>,
        target: u64,
    ) -> Result<Vec<Partition>> {
        let b = &self.build;
        let mut out = Vec::new();
        let mut start = 0;
        let mut inserted = 0;
        let mut grid = 1;
        let labels = extension.map_or(&[][..], |e| e.placements.as_slice());
        // Translate merged ranks without materializing the old vocabulary or a
        // full rank vector, including for full-mode label tables.
        let locate = |rank| labels.binary_search_by_key(&rank, |p| p.rank);
        // Lend one key, whose reconstruction is charged before it is allocated.
        let read_key = |rank, read: &mut dyn FnMut(&[u8]) -> Result<()>| match locate(rank) {
            Ok(i) => read(&extension.unwrap().keys[i]),
            Err(i) => v
                .get_with_shared_prefix_controlled_in(
                    rank - i as u64,
                    &mut Vec::new(),
                    |old, new| self.hold((old + new) as u64),
                    |_| Ok(()),
                    |_| Ok(()),
                    |_, key| read(key),
                )?
                .ok_or_else(|| bad("missing source key")),
        };
        let fence = |rank| -> Result<String> {
            let mut hex = String::new();
            read_key(rank, &mut |key| {
                self.keep(2 * key.len() as u64)?;
                hex = key_hex(key);
                Ok(())
            })?;
            Ok(hex)
        };
        let payload = |rank| match locate(rank) {
            Ok(i) => labels[i].id.payload(),
            Err(i) => v.id_for_rank(VocabRank(rank - i as u64)).payload(),
        };
        let on_grid = |n: u64| n.is_multiple_of(1 << b.shift);
        for (i, p) in old.partitions.iter().enumerate() {
            let before = inserted;
            let mut end = start + p.terms;
            while inserted < labels.len()
                && (labels[inserted].rank < end || i + 1 == old.partitions.len())
            {
                inserted += 1;
                end += 1;
            }
            if before == inserted {
                let stem = p.owner.stem("v");
                for (ext, f) in [
                    ("dat", Some(&p.dat)),
                    ("idx", Some(&p.idx)),
                    ("off", Some(&p.off)),
                    ("fsst", p.fsst.as_ref()),
                    ("num", p.num.as_ref()),
                    ("ids", p.ids.as_ref()),
                ] {
                    if let Some(file) = f {
                        self.link(&stem, ext, file)?
                    }
                }
                grid += p.grid_count;
                self.keep(fence_bytes(p))?;
                out.push(p.clone());
                start = end;
                continue;
            }
            while start < end {
                // Avoid repeatedly splitting a single-key suffix off a hot
                // partition. Distribute complete front-code blocks locally.
                let left = end - start;
                let cuts = left.div_ceil(target);
                let width = left
                    .div_ceil(cuts)
                    .next_multiple_of(crate::vocab::FC_BLOCK as u64);
                let stop = (start + width).min(end);
                let terms = stop - start;
                let mut writer = b.vocab_writer(p.codec, start, stop, read_key)?;
                writer.limit_fsst_batch(self.fsst_batch);
                let first_new = labels.partition_point(|p| p.rank < start);
                let past_new = labels.partition_point(|p| p.rank < stop);
                let mut next = first_new;
                let mut rank = start;
                let mut grid_count = 0u64;
                // The buffers of the source's reader and of the writer grow in turn, and
                // each growth is charged beside what the other one holds.
                let (reading, writing) = (Cell::new(0u64), Cell::new(0u64));
                let mut push = |rank: u64, value: &[u8]| -> Result<()> {
                    if rank.is_multiple_of(4096) {
                        (b.interrupt)()?;
                    }
                    writing.set(writer.push_bytes(value.len()));
                    self.hold(reading.get().saturating_add(writing.get()))?;
                    writer.push(value)?;
                    grid_count += u64::from(on_grid(payload(rank)));
                    Ok(())
                };
                let new_keys = &extension.ok_or_else(|| bad("missing extension"))?.keys;
                v.for_each_range(
                    start - first_new as u64..stop - past_new as u64,
                    |bytes| {
                        self.hold(writing.get().saturating_add(bytes))?;
                        reading.set(bytes);
                        Ok(())
                    },
                    |value| {
                        while next < past_new && labels[next].rank == rank {
                            push(rank, &new_keys[next])?;
                            next += 1;
                            rank += 1;
                        }
                        push(rank, value)?;
                        rank += 1;
                        Ok(())
                    },
                )?;
                while next < past_new && labels[next].rank == rank {
                    push(rank, &new_keys[next])?;
                    next += 1;
                    rank += 1;
                }
                if rank != stop || writer.finish()? != terms {
                    return Err(bad("partition row count"));
                }
                let owner = self.build.origin(self.uuid, out.len())?;
                let stem = owner.stem("v");
                let src = b.scratch.join("vocab");
                let install = |ext| b.install(&src, &stem, ext);
                let exceptions = terms - grid_count;
                let ids = if exceptions > 0 {
                    let sparse = exceptions <= grid_count / 16;
                    let mut w = BufWriter::new(File::create_new(src.with_extension("ids"))?);
                    w.write_all(b"SPKVIDS\0")?;
                    w.write_all(&1u32.to_le_bytes())?;
                    w.write_all(&[if sparse { 1 } else { 2 }, 0, 0, 0])?;
                    w.write_all(&(if sparse { exceptions } else { terms }).to_le_bytes())?;
                    for rank in start..stop {
                        if rank.is_multiple_of(4096) {
                            (b.interrupt)()?;
                        }
                        let id = payload(rank);
                        if sparse && on_grid(id) {
                            continue;
                        }
                        w.write_all(&id.to_le_bytes())?;
                        if sparse {
                            w.write_all(&(rank - start).to_le_bytes())?;
                        }
                    }
                    w.flush()?;
                    w.get_ref().sync_all()?;
                    drop(w);
                    Some(install("ids")?)
                } else {
                    None
                };
                out.push(Partition {
                    owner,
                    codec: p.codec,
                    terms,
                    first: fence(start)?,
                    last: fence(stop - 1)?,
                    first_id: payload(start),
                    last_id: payload(stop - 1),
                    grid_start: grid,
                    grid_count,
                    exceptions,
                    ids,
                    dat: install("dat")?,
                    off: install("off")?,
                    idx: install("idx")?,
                    fsst: p.fsst.as_ref().map(|_| install("fsst")).transpose()?,
                    num: src
                        .with_extension("num")
                        .try_exists()?
                        .then(|| install("num"))
                        .transpose()?,
                });
                grid += grid_count;
                start = stop;
            }
        }
        Ok(out)
    }

    fn permutation(
        &self,
        old: &[Range],
        snap: &Snapshot,
        perm: Perm,
        blocks: u64,
    ) -> Result<(Vec<Range>, u64)> {
        let idx = snap.generation.perm(perm);
        let ins = &snap.delta.ins[perm.index()];
        let del = &snap.delta.del[perm.index()];
        let mut out = Vec::new();
        let mut copied = 0;
        let mut lo = 0;
        let mut lower = Unbounded;
        let b = &self.build;
        for i in 0..old.len().max(1) {
            (b.interrupt)()?;
            let range = old.get(i);
            let hi = lo + range.map_or(0, |r| r.blocks as usize);
            let upper = if i + 1 < old.len() {
                Included(old[i].last)
            } else {
                Unbounded
            };
            let mut add = ins.range((lower, upper)).peekable();
            let mut remove = del.range((lower, upper)).peekable();
            if let Some(r) = range
                && add.peek().is_none()
                && remove.peek().is_none()
            {
                let stem = r.owner.stem(perm.name());
                self.link(&stem, "meta", &r.meta)?;
                self.link(&stem, "seg", &r.seg)?;
                crate::store::tier::reuse(
                    self.store,
                    self.source,
                    self.build.dir,
                    perm,
                    r,
                    || self.link_fenced(&stem, "dat", &r.dat),
                )?;
                copied += u64::from(r.blocks);
                out.push(r.clone());
            } else {
                // A bit flip can still decode into ordered keys. Verify the
                // source before assigning any new digests, including on repack.
                let _verified = range
                    .map(|_| idx.verified_range(lo, b.interrupt))
                    .transpose()?;
                let count = range.map_or(0, |r| r.rows) + ins.count_range((lower, upper)) as u64;
                let count = count
                    .checked_sub(del.count_range((lower, upper)) as u64)
                    .ok_or_else(|| bad("negative range count"))?;
                let needed = count.div_ceil(BLOCK_ROWS as u64);
                let width = needed.div_ceil(needed.div_ceil(blocks).max(1));
                let mut sink = Sink {
                    candidate: self,
                    perm,
                    blocks: width,
                    out: &mut out,
                    pending: None,
                };
                for block in lo..hi {
                    (b.interrupt)()?;
                    // A range still packs every non-final block to capacity.
                    // Reuse aligned frames while both inputs start a block.
                    if sink
                        .pending
                        .as_ref()
                        .is_none_or(|p| p.rows.is_multiple_of(BLOCK_ROWS as u64))
                        && idx.patchable(block, b.shift)
                    {
                        let m = &idx.blocks[block];
                        let from = if block == lo {
                            lower
                        } else {
                            Excluded(idx.blocks[block - 1].last)
                        };
                        let to = if block + 1 == hi {
                            upper
                        } else {
                            Included(m.last)
                        };
                        let rows = (m.rows as usize + ins.count_range((from, to)))
                            .checked_sub(del.count_range((from, to)))
                            .ok_or_else(|| bad("negative patch count"))?;
                        if rows == BLOCK_ROWS
                            || (block + 1 == hi && (1..BLOCK_ROWS).contains(&rows))
                        {
                            let pending = sink.start(m.first)?;
                            let (first, last) = pending.writer.patch_block(
                                idx,
                                block,
                                rows,
                                &mut add,
                                &mut remove,
                                b.interrupt,
                            )?;
                            if pending.rows == 0 {
                                pending.first = first;
                            }
                            pending.last = last;
                            pending.rows += rows as u64;
                            if pending.rows == width * BLOCK_ROWS as u64 {
                                sink.flush()?;
                            }
                            continue;
                        }
                    }
                    let data = idx.decode_block(block)?;
                    for row in 0..data.len() {
                        if row.is_multiple_of(4096) {
                            (b.interrupt)()?;
                        }
                        let k = data.key(row);
                        while let Some(n) = add.next_if(|n| **n < k) {
                            sink.push(*n)?;
                        }
                        if add.peek().is_some_and(|n| **n == k)
                            || remove.peek().is_some_and(|d| **d < k)
                        {
                            return Err(bad("inconsistent delta key"));
                        }
                        if remove.next_if(|n| **n == k).is_none() {
                            sink.push(k)?;
                        }
                    }
                }
                if remove.next().is_some() {
                    return Err(bad("absent deleted row"));
                }
                for k in add {
                    sink.push(*k)?;
                }
                sink.flush()?;
            }
            lo = hi;
            if let Some(r) = range {
                lower = Excluded(r.last);
            }
        }
        Ok((out, copied))
    }
}

struct Pending {
    writer: PermWriter,
    first: Key,
    last: Key,
    rows: u64,
}
struct Sink<'a, 'b> {
    candidate: &'a Candidate<'b>,
    perm: Perm,
    blocks: u64,
    out: &'a mut Vec<Range>,
    pending: Option<Pending>,
}
impl Sink<'_, '_> {
    fn start(&mut self, k: Key) -> Result<&mut Pending> {
        let b = &self.candidate.build;
        if self.pending.is_none() {
            let mut writer = PermWriter::create(b.scratch, self.perm)?;
            writer.shift = b.shift;
            self.pending = Some(Pending {
                writer,
                first: k,
                last: k,
                rows: 0,
            });
        }
        Ok(self.pending.as_mut().unwrap())
    }
    fn push(&mut self, k: Key) -> Result<()> {
        let interrupt = self.candidate.build.interrupt;
        let blocks = self.blocks;
        let p = self.start(k)?;
        if p.rows.is_multiple_of(4096) {
            interrupt()?;
        }
        p.writer.push(k)?;
        p.last = k;
        p.rows += 1;
        if p.rows == blocks * BLOCK_ROWS as u64 {
            self.flush()?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        let Some(p) = self.pending.take() else {
            return Ok(());
        };
        let b = &self.candidate.build;
        self.out.push(b.finish_range(
            p.writer,
            self.perm,
            self.candidate.uuid,
            self.out.len(),
            (p.first, p.last),
            p.rows,
        )?);
        Ok(())
    }
}

pub(in crate::store) fn compact(
    store: &Store,
    snap: &Snapshot,
    dir: &Path,
    next_bnode: u64,
    bopts: &crate::builder::BuildOptions,
    interrupt: &crate::builder::InterruptFn,
) -> Result<std::result::Result<(IndexMeta, u64, u64), String>> {
    let g = &snap.generation;
    let old = g.meta.directory.as_deref().unwrap();
    let layered = *crate::format6::runs::WRITE
        && g.linked().is_none()
        && store.tier_binding.is_none()
        && !snap.has_cold_ranges();
    if !layered && (*crate::format6::runs::WRITE || old.layout.is_some()) {
        return Ok(Err("immutable runs require a full fold".into()));
    }
    let layout = layered.then(|| {
        old.layout
            .clone()
            .unwrap_or_else(|| crate::format6::runs::Layout::seed(old.build, g.meta.quads))
    });
    if layout
        .as_ref()
        .is_some_and(|l| !l.fits(old, snap.delta.inserts() + snap.delta.deletes()))
    {
        return Ok(Err("immutable run budget requires a full fold".into()));
    }
    if g.meta.virtual_gspo() {
        // A first named insert is served from Delta until a full fold builds
        // the seventh physical order. Never patch GSPO from SPO bytes.
        let inserts = &snap.delta.ins[Perm::Gspo.index()];
        let graph = Id::DEFAULT_GRAPH.0;
        if inserts.count_range([graph, 0, 0, 0]..=[graph, u64::MAX, u64::MAX, u64::MAX])
            != inserts.len()
        {
            return Ok(Err("named graph requires physical GSPO".into()));
        }
    }
    if g.dir.is_none() || g.vocab.is_empty() {
        return Ok(Err("no partitioned base vocabulary".into()));
    }
    // Numeric columns are optional on open. A partial build must not
    // preserve a descriptor whose derived file disappeared.
    let source = g
        .linked()
        .map_or_else(|| g.dir.as_deref().unwrap(), |l| l.base_dir());
    for partition in &old.partitions {
        interrupt()?;
        if partition.num.is_some()
            && !source
                .join(partition.owner.stem("v"))
                .with_extension("num")
                .try_exists()?
        {
            return Ok(Err("missing numeric column".into()));
        }
    }
    let mut work = Working::new(bopts, old)?;
    let extension = match new_terms(snap, &**interrupt, &mut |bytes| {
        work.standing.try_admit(bytes)
    })? {
        Ok(e) => e,
        Err(reason) => return Ok(Err(reason)),
    };
    let terms = g.vocab.len() + extension.as_ref().map_or(0, |e| e.keys.len() as u64);
    let snap = extension.as_ref().map_or(snap, |e| &*e.translated);
    let quads = (g.meta.quads + snap.delta.inserts() as u64)
        .checked_sub(snap.delta.deletes() as u64)
        .ok_or_else(|| bad("negative row count"))?;
    let delta_rows = snap.delta.inserts() + snap.delta.deletes();
    // Refuse a limit that one of the phases of known size exceeds before writing any
    // member. The patterns and the statistics can still exceed it further on.
    let reifies = g.vocab.find_id(crate::reifiers::RDF_REIFIES_KEY).is_some()
        || extension.as_ref().is_some_and(|e| {
            e.keys
                .iter()
                .any(|key| key == crate::reifiers::RDF_REIFIES_KEY)
        });
    let largest = [
        work.output(),
        work.stats(),
        if reifies { work.reifiers(g) } else { 0 },
        layout.as_ref().map_or(0, |l| Working::runs(l, delta_rows)),
    ];
    drop(work.lease(largest.into_iter().max().unwrap_or(0))?);

    fs::create_dir_all(dir)?;
    let members = RefCell::new(Members {
        output: work.lease(work.output())?,
        kept: work.lease(0)?,
    });
    let scratch = tempfile::tempdir_in(dir)?;
    let c = Candidate {
        build: Build {
            dir,
            scratch: scratch.path(),
            dataset: store.dataset_id(),
            generation: commit::generation_number(
                dir.file_name().and_then(|n| n.to_str()).unwrap_or(""),
            ),
            shift: old.shift,
            interrupt: &**interrupt,
        },
        uuid: uuid::Uuid::new_v4(),
        source,
        store,
        fsst_batch: work.fsst_batch(),
        members: &members,
    };
    let (target, blocks) = targets(terms, quads);
    let mut d = Directory {
        layout: None,
        build: c.uuid,
        shift: old.shift,
        partitions: c.partitions(old, &g.vocab, extension.as_ref(), target)?,
        empty_vocab_codec: None,
        permutations: Default::default(),
        stats: old.stats.clone(),
        stats_binary: None,
        patterns_file: None,
        reifiers_file: None,
    };
    let v = if layered && d.partitions == old.partitions {
        // Every vocabulary member was linked or copied and verified above.
        g.vocab.clone()
    } else {
        std::sync::Arc::new(open_vocabulary(dir, &d, &mut work, &**interrupt)?)
    };
    let mut copied = 0;
    let mut rewritten = 0;
    if let Some(layout) = layout {
        let _rows = work.lease(Working::runs(&layout, delta_rows))?;
        d.layout = Some(c.flush(old, snap, layout)?);
        d.permutations = old.permutations.clone();
        copied = Perm::ALL
            .iter()
            .flat_map(|p| old.permutations.get(*p))
            .map(|r| u64::from(r.blocks))
            .sum();
    } else {
        for (perm, out) in d.permutations.outputs() {
            if perm == Perm::Gspo && g.meta.virtual_gspo() {
                continue;
            }
            let (ranges, n) = c.permutation(old.permutations.get(perm), snap, perm, blocks)?;
            copied += n;
            rewritten += g.perm(perm).blocks.len() as u64 - n;
            *out = ranges;
        }
    }
    scratch.close()?;
    let Members { output, mut kept } = members.into_inner();
    drop(output);
    work.standing
        .try_merge(&mut kept)
        .expect("both leases are of one pool");
    let phase = work.lease(work.stats())?;
    let stats = update_stats(
        snap,
        &v,
        &incremental_pool_for(bopts)?,
        StatsScratch::within(work.limit),
    )?;
    if stats.value.quads != quads || terms != v.len() {
        return Err(bad("partial build counts"));
    }
    stats.write(dir)?;
    drop(phase);
    d.stats_binary = binary_stats(dir, &**interrupt)?;
    d.stats = Descriptor::read(&dir.join("stats.json"), &**interrupt)?;
    let mut phase = work.lease(0)?;
    let patterns = rewrite_patterns(snap, dir, bopts.patterns, interrupt, &mut |bytes| {
        phase.try_admit(bytes)
    })?;
    drop(phase);
    d.patterns_file = sidecar(dir, &**interrupt, "patterns.bin", patterns.format != 0)?;
    let phase = RefCell::new(work.lease(if reifies {
        crate::reifiers::working_bytes(work.limit)
    } else {
        0
    })?);
    let reifiers = rebuild_reifiers(
        dir,
        &v,
        interrupt,
        work.limit,
        &mut |bytes| phase.borrow_mut().try_admit(bytes),
        || {
            if work.limit.is_none() {
                return PermIndex::open_ranges(dir, Perm::Pos, &d, &mut Unlimited);
            }
            open_charged(&mut phase.borrow_mut(), &**interrupt, |budget| {
                PermIndex::open_ranges(dir, Perm::Pos, &d, budget)
            })
        },
    )?;
    drop(phase);
    d.reifiers_file = sidecar(dir, &**interrupt, "reifiers.bin", reifiers.bytes > 0)?;
    let prefixes = store.prefixes_admitted(|bytes| work.standing.try_admit(bytes))?;
    let mut meta = IndexMeta::generation(
        quads,
        terms,
        next_bnode.max(g.meta.next_bnode),
        prefixes,
        g.meta.features.clone(),
        patterns,
        reifiers,
    );
    // the names and slots that the directory's validation collects, then the encoding
    let members: usize = d.partitions.len()
        + Perm::ALL
            .iter()
            .map(|p| d.permutations.get(*p).len())
            .sum::<usize>();
    let mut phase = work.lease(members as u64 * MEMBER_BYTES)?;
    d.attach(&mut meta)?;
    store.require_generation_reader(meta.required_reader(false))?;
    let encoded = meta.encoded_admitted(|bytes| phase.try_admit(bytes))?;
    IndexMeta::sync_generation(dir, encoded, || Ok(()))?;
    drop(phase);
    Ok(Ok((meta, rewritten, copied)))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn format6_bounded_runs_and_tail_sentinel() {
        let run = |a, b, g, k| {
            let mut labels = Vec::new();
            allocate(a, b, g, k, |n| labels.push(n)).then_some(labels)
        };
        assert_eq!(run(1024, 2048, 10, 2).unwrap(), [1280, 1536]);
        assert_eq!(run(0, 1024, 10, 2).unwrap(), [512, 768]);
        assert_eq!(run(1024, 1900, 10, 2).unwrap(), [1388, 1644]);
        assert_eq!(
            run(1024, 1030, 10, 5).unwrap(),
            [1025, 1026, 1027, 1028, 1029]
        );
        assert!(run(1024, 1030, 10, 6).is_none());
        assert_eq!(
            run(END - 2048, END, 10, 3).unwrap(),
            [END - 1024, END - 768, END - 512]
        );
        assert!(run(END - 1024, END, 9, 513).is_none());
        for g in 0..60 {
            let step = 1u64 << g;
            let last = END - step;
            assert_eq!(run(last - step, END, g, 1).unwrap(), [last]);
            assert_eq!(run(last, END, g, 1).is_some(), g > 0);
        }
    }

    fn within(limit: Option<u64>) -> Working {
        let opts = crate::builder::BuildOptions {
            memory_budget: limit,
            ..Default::default()
        };
        let pool = partial_pool_for(&opts);
        Working {
            limit,
            standing: pool.reserve(0).unwrap(),
            pool,
        }
    }

    fn members(work: &Working) -> RefCell<Members> {
        RefCell::new(Members {
            output: work.lease(work.output()).unwrap(),
            kept: work.lease(0).unwrap(),
        })
    }

    // `delta_key_copies` is not built for every target without the geo feature.
    #[cfg(unix)]
    #[test]
    fn a_refused_term_is_never_copied() {
        use crate::vocab::delta::delta_key_copies;
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path(), Default::default()).unwrap();
        let insert = |term: &str| {
            crate::sparql::update::update(
                &store,
                &format!("INSERT DATA {{ <urn:a> <urn:b> <{term}> }}"),
                &Default::default(),
            )
            .unwrap();
        };
        insert("urn:c");
        store
            .compact_with(&CompactOptions {
                format6: true,
                ..Default::default()
            })
            .unwrap();
        let long = format!("urn:{}", "x".repeat(1 << 20));
        insert(&long);
        let snap = store.snapshot();
        let before = delta_key_copies();
        let mut asked = 0;
        let result = new_terms(&snap, &|| Ok(()), &mut |bytes| {
            asked = bytes;
            Err(Error::BudgetExceeded(crate::Budget {
                kind: crate::BudgetKind::Memory,
                limit: 0,
                requested: bytes,
            }))
        });
        assert!(matches!(result, Err(Error::BudgetExceeded(_))));
        assert!(asked > long.len() as u64, "{asked}");
        assert_eq!(delta_key_copies(), before, "a refused key was copied");
        let extension = new_terms(&snap, &|| Ok(()), &mut |_| Ok(()));
        assert!(matches!(extension, Ok(Ok(Some(_)))));
        assert_eq!(delta_key_copies(), before + 1);
    }

    /// Keys of 2 MiB, which one FSST batch of 4 MiB still collects to the end of their
    /// block of 16, are charged as the writer's buffers grow, and so are their fences
    /// and the vocabulary that holds them.
    #[test]
    fn long_keys_cannot_exceed_the_grant_of_the_partition_writer() {
        use crate::builder::{MIN_PLAN_BYTES, VocabCodec};
        const LONG: usize = 2 << 20;
        for (codec, limit, fits) in [
            (VocabCodec::Fsst, MIN_PLAN_BYTES, false),
            (VocabCodec::Fsst, 512 << 20, true),
            (VocabCodec::Front, MIN_PLAN_BYTES, true),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let dir = temp.path();
            let scratch = tempfile::tempdir_in(dir).unwrap();
            let next = tempfile::tempdir_in(dir).unwrap();
            let store = Store::in_memory(Default::default());
            let build = Build {
                dir,
                scratch: scratch.path(),
                dataset: store.dataset_id(),
                generation: 1,
                shift: 48,
                interrupt: &|| Ok(()),
            };
            let mut m = IndexMeta {
                quads: 64,
                terms: 64,
                created: crate::builder::now_rfc3339(),
                ..Default::default()
            };
            build
                .fixture(
                    &mut m,
                    |i| format!("<urn:s{i:02}").into_bytes(),
                    16,
                    16,
                    codec,
                )
                .unwrap();
            let old = m.directory.as_deref().unwrap();
            let v = Vocab::open_partitioned(dir, old, &mut Unlimited)
                .unwrap()
                .value;
            let entries = (0..16)
                .map(|i| {
                    let mut key = format!("<urn:s18!{i:02}").into_bytes();
                    key.resize(LONG, b'x');
                    (key, Id::delta(i))
                })
                .collect::<Vec<_>>();
            let placements = place(&v, 48, &entries, &|| Ok(())).unwrap().unwrap();
            let extension = Extension {
                keys: entries.into_iter().map(|(k, _)| k).collect(),
                placements,
                translated: Box::new((*store.snapshot()).clone()),
            };
            let mut work = within(Some(limit));
            let members = members(&work);
            let before = members.borrow().output.bytes();
            let c = Candidate {
                build: Build {
                    dir: next.path(),
                    generation: 2,
                    ..build
                },
                uuid: uuid::Uuid::new_v4(),
                source: dir,
                store: &store,
                fsst_batch: work.fsst_batch(),
                members: &members,
            };
            let result = c.partitions(old, &v, Some(&extension), 16);
            if !fits {
                assert!(matches!(result, Err(Error::BudgetExceeded(b)) if b.limit == limit));
                continue;
            }
            let mut d = old.clone();
            d.build = c.uuid;
            d.partitions = result.unwrap();
            if codec == VocabCodec::Fsst {
                assert!(
                    members.borrow().output.bytes() > before,
                    "the batch's long keys were not charged"
                );
            }
            // Both long fences of the two partitions, as hexadecimal text.
            let fences: u64 = d.partitions.iter().map(fence_bytes).sum();
            assert!(fences > 4 * LONG as u64);
            assert!(members.borrow().kept.bytes() >= fences);
            drop(members);

            // The new vocabulary keeps the last key of each partition.
            let new = open_vocabulary(next.path(), &d, &mut work, &|| Ok(())).unwrap();
            assert!(work.standing.bytes() >= LONG as u64);
            for (key, p) in extension.keys.iter().zip(&extension.placements) {
                assert_eq!(new.find_id(key), Some(p.id));
            }
            drop(new);
            // room to compare the fences, but not to open the vocabulary
            let mut small = within(Some(9 << 20));
            assert!(matches!(
                open_vocabulary(next.path(), &d, &mut small, &|| Ok(())),
                Err(Error::BudgetExceeded(_))
            ));
        }
    }

    #[test]
    fn format6_missing_numeric_column_falls_back_before_reuse() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path(), Default::default()).unwrap();
        crate::sparql::update::update(&store, r#"INSERT DATA { <urn:a> <urn:b> "00001"^^<http://www.w3.org/2001/XMLSchema#integer> }"#, &Default::default()).unwrap();
        let options = CompactOptions {
            format6: true,
            partial: Some(PartialMode::Always),
            ..Default::default()
        };
        store.compact_with(&options).unwrap();
        let snap = store.snapshot();
        let part = snap
            .generation
            .meta
            .directory
            .as_ref()
            .unwrap()
            .partitions
            .iter()
            .find(|p| p.num.is_some())
            .unwrap();
        fs::remove_file(
            snap.generation
                .dir
                .as_ref()
                .unwrap()
                .join(part.owner.stem("v"))
                .with_extension("num"),
        )
        .unwrap();
        let report = store.compact_with(&options).unwrap();
        assert_eq!(report.mode, "full");
        assert_eq!(
            report.full_reason.as_deref(),
            Some("missing numeric column")
        );
        assert_eq!(store.snapshot().len(), 1);
    }

    #[cfg(unix)]
    #[test]
    fn format6_split_only_the_hot_partition_and_reuse_ranges() {
        use std::os::unix::fs::MetadataExt;
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let scratch = tempfile::tempdir_in(dir).unwrap();
        let next = tempfile::tempdir_in(dir).unwrap();
        let store = Store::in_memory(Default::default());
        let build = Build {
            dir,
            scratch: scratch.path(),
            dataset: store.dataset_id(),
            generation: 1,
            shift: 48,
            interrupt: &|| Ok(()),
        };
        let id = |i: u64| Id::new(id::Tag::Vocab, (i + 1) << 48);
        let mut m = IndexMeta {
            quads: 64,
            terms: 64,
            created: crate::builder::now_rfc3339(),
            ..Default::default()
        };
        build
            .fixture(
                &mut m,
                |i| format!("<urn:s{i:02}").into_bytes(),
                16,
                16,
                crate::builder::VocabCodec::Front,
            )
            .unwrap();
        let old = m.directory.as_deref().unwrap();
        let v = Vocab::open_partitioned(dir, old, &mut Unlimited)
            .unwrap()
            .value;
        let mut snap = (*store.snapshot()).clone();
        let mut generation = Generation::empty(DeltaVocab::in_memory());
        generation.perms = Perm::ALL
            .into_iter()
            .map(|p| PermIndex::open_ranges(dir, p, old, &mut Unlimited).unwrap())
            .collect();
        snap.generation = Arc::new(generation);
        let entries = (0..64)
            .map(|i| (format!("<urn:s18!{i:02}").into_bytes(), Id::delta(i)))
            .collect::<Vec<_>>();
        let placements = place(&v, 48, &entries, &|| Ok(())).unwrap().unwrap();
        for item in &placements {
            assert!(
                snap.delta
                    .insert_quad(&[item.id, id(0), item.id, Id::DEFAULT_GRAPH])
            );
        }
        let extension = Extension {
            keys: entries.into_iter().map(|(k, _)| k).collect(),
            placements,
            translated: Box::new(snap),
        };
        let members = members(&within(None));
        let c = Candidate {
            build: Build {
                dir: next.path(),
                generation: 2,
                ..build
            },
            uuid: uuid::Uuid::new_v4(),
            source: dir,
            store: &store,
            fsst_batch: usize::MAX,
            members: &members,
        };
        let mut d = old.clone();
        d.build = c.uuid;
        d.partitions = c.partitions(old, &v, Some(&extension), 16).unwrap();
        assert!(d.partitions.iter().any(|p| p.grid_count == 0));
        let new = Vocab::open_partitioned(next.path(), &d, &mut Unlimited)
            .unwrap()
            .value;
        v.for_each(|r, k| assert_eq!(new.find_id(k), v.id_at(VocabRank(r))));
        for (key, p) in extension.keys.iter().zip(&extension.placements) {
            assert_eq!(new.find_id(key), Some(p.id));
            assert_eq!(new.rank(p.id), Some(VocabRank(p.rank)));
        }
        let shared = |stem: String, extensions: &[&str]| {
            for ext in extensions {
                let inode = |root: &Path| {
                    root.join(&stem)
                        .with_extension(ext)
                        .metadata()
                        .unwrap()
                        .ino()
                };
                assert_eq!(inode(dir), inode(next.path()));
            }
        };
        for i in [0, 2, 3] {
            shared(old.partitions[i].owner.stem("v"), &["dat", "idx", "off"]);
        }
        for perm in Perm::ALL {
            let ranges = old.permutations.get(perm);
            let (new, copied) = c
                .permutation(ranges, &extension.translated, perm, 1)
                .unwrap();
            assert_eq!(copied, 3);
            for i in [0, 2, 3] {
                assert_eq!(ranges[i], new[i]);
                shared(new[i].owner.stem(perm.name()), &["dat", "meta", "seg"]);
            }
            assert_eq!(new[1].rows, 80);
            assert_eq!(new[1].owner.build, c.uuid);
        }
    }
}
