//! The hash join kernel: one flat table of the build rows grouped by key, and one probe
//! loop that takes a probe batch and an output room and returns pairs of rows.
//!
//! The build rows are grouped by key into one flat array, so that a key's rows are one
//! slice in build order. A build side of [`PART_MIN`] rows or more is split by bits of a
//! hash of the key into partitions of about [`PART_ROWS`] rows, whose tables stay in the
//! CPU caches while they are built, in parallel. A probe joins in two passes: the first
//! finds the pairs of probe and build rows, up to the output's room, and the second
//! gathers each output column from the pairs. An OPTIONAL condition is evaluated once
//! over the gathered candidate rows of a chunk.
//!
//! The kernel has the five join modes and knows nothing about who runs it. The eager
//! executor probes its whole input in parallel pieces, and the cursor probes the
//! batches it pulls and resumes where the room ran out. A probe row whose key is unbound
//! visits every build row, and build rows that leave the key unbound are visited by
//! every probe row, which is the UNDEF-compatible nested loop for the keys the hash
//! cannot take.
use crate::error::{Error, Result};
use crate::id::{Id, Tag};
use crate::sparql::charged::IdMap;
use crate::sparql::charged::{Account, Charged, IdBuildHasher};
use crate::sparql::ctx::{Ctx, RetainedCharge};
use crate::sparql::eqkey::{EqKey, eq_key};
use crate::sparql::exec;
use crate::sparql::exists::Warmup;
use crate::sparql::expr::Expr;
use crate::sparql::table::{Table, VarId};
use rayon::prelude::*;
use std::collections::HashSet;

/// The build row of a pair that has none: the OPTIONAL extension of a probe row.
pub(crate) const NO_ROW: u32 = u32::MAX;

/// What a join keeps of the pairs its probe finds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Mode {
    Inner,
    Optional,
    Semi,
    Anti,
    Minus,
}

/// Rows per partition of a hash join's build side: a partition's table of about 24 bytes
/// per row fits in the per-core cache.
const PART_ROWS: usize = 8192;

/// Build sides with fewer rows have one partition, built on one thread: their table fits
/// in the caches anyway, and handing pieces to other threads costs more than it saves.
const PART_MIN: usize = 4 * PROBE_PIECE;

/// Probe rows per parallel piece of an eager join, and the pairs one call of the probe
/// loop returns to it before the output is checked against the budget.
pub(crate) const PROBE_PIECE: usize = 1 << 15;

/// Build rows grouped on one shared column. A bound key's rows are one slice of its
/// partition's `rows`, in build order. Rows that leave the key unbound are compatible
/// with every probe value, so every bound probe also visits them, and an unbound probe
/// visits every build row.
pub(crate) struct HashIndex {
    /// The probe column that carries the key.
    probe: usize,
    /// The partition of a key is its mixed hash shifted right by this (64: one).
    shift: u32,
    parts: Vec<Part>,
    unbound: Vec<u32>,
    _charge: Option<RetainedCharge>,
}

struct Part {
    /// Where each key's rows start in `rows`, and how many there are.
    slots: IdMap<Id, (u32, u32)>,
    rows: Vec<u32>,
}

/// The bytes a hash map of `capacity` entries of `entry` bytes allocates.
pub(crate) fn map_bytes(capacity: usize, entry: u64) -> u64 {
    let buckets = (capacity.saturating_mul(8) / 7).next_power_of_two() as u64;
    buckets.saturating_mul(entry + 1)
}

/// A hash of an id for choosing its partition, unlike the hash tables' own hash (whose
/// high bits pick the slots' tags).
#[inline]
fn mix(k: u64) -> u64 {
    (k ^ (k >> 29)).wrapping_mul(0x9e37_79b9_7f4a_7c15)
}

impl HashIndex {
    /// Index `build` on its column `column`, which probe column `probe` is compared
    /// with. Row numbers are 32 bits wide, and the grouped rows, the unbound rows and
    /// the key tables are charged before they grow.
    pub(crate) fn new(ctx: &Ctx, build: &Table, column: usize, probe: usize) -> Result<Self> {
        Self::from_keys(ctx, &build.cols[column], probe)
    }

    /// Index a column the build plan guarantees is bound on every row. Below
    /// `PART_MIN`, group the build rows directly from their row numbers.
    pub(crate) fn from_bound(ctx: &Ctx, keys: &[Id], probe: usize) -> Result<Self> {
        debug_assert!(
            keys.iter().all(|key| !key.is_undef()),
            "a bound hash key cannot be UNDEF"
        );
        Self::build(ctx, keys, probe, true)
    }

    /// Index the build rows on the keys `keys`, one per row, which probe column `probe`
    /// is compared with unless the probe hashes [`Join::probe_key_cols`].
    pub(crate) fn from_keys(ctx: &Ctx, keys: &[Id], probe: usize) -> Result<Self> {
        Self::build(ctx, keys, probe, false)
    }

    fn build(ctx: &Ctx, keys: &[Id], probe: usize, bound_keys: bool) -> Result<Self> {
        let rows = crate::sparql::table::row_end(keys.len())?;
        let n = rows as usize;
        // The slot of every row and the grouped rows coexist with a key table that may
        // hold a key per row, and with its old buckets while it grows.
        let mut charge =
            ctx.retained_charge((n as u64) * 12 + map_bytes(n, 16).saturating_mul(3) / 2 + 1024)?;
        let bits = if n < PART_MIN {
            0
        } else {
            (n / PART_ROWS).next_power_of_two().trailing_zeros().min(12)
        };
        let shift = 64 - bits;
        let mut unbound = Vec::new();
        let parts = if bits == 0 && bound_keys {
            vec![Part::build(ctx, keys, 0..rows)?]
        } else if bits == 0 {
            let mut bound = Vec::with_capacity(n);
            for (row, key) in keys.iter().enumerate() {
                if row.is_multiple_of(1024) {
                    ctx.check()?;
                }
                if key.is_undef() {
                    unbound.push(row as u32);
                } else {
                    bound.push(row as u32);
                }
            }
            vec![Part::build(ctx, keys, bound.iter().copied())?]
        } else {
            // The bound rows of each partition, in row order (a counting sort on the
            // partition).
            let part_of = |k: Id| (mix(k.0) >> shift) as usize;
            let mut count = vec![0u32; 1 << bits];
            for (row, key) in keys.iter().enumerate() {
                if row.is_multiple_of(4096) {
                    ctx.check()?;
                }
                if key.is_undef() {
                    unbound.push(row as u32);
                } else {
                    count[part_of(*key)] += 1;
                }
            }
            let mut at: Vec<u32> = Vec::with_capacity(count.len() + 1);
            let mut sum = 0u32;
            at.push(0);
            for c in &count {
                sum += c;
                at.push(sum);
            }
            let mut next = at.clone();
            let mut order = vec![0u32; sum as usize];
            for (row, key) in keys.iter().enumerate() {
                if key.is_undef() {
                    continue;
                }
                let p = &mut next[part_of(*key)];
                order[*p as usize] = row as u32;
                *p += 1;
            }
            ctx.check()?;
            (0..count.len())
                .into_par_iter()
                .map(|p| {
                    let rows = &order[at[p] as usize..at[p + 1] as usize];
                    Part::build(ctx, keys, rows.iter().copied())
                })
                .collect::<Result<_>>()?
        };
        unbound.shrink_to_fit();
        if let Some(charge) = &mut charge {
            let held: u64 = parts
                .iter()
                .map(|part| part.rows.capacity() as u64 * 4 + map_bytes(part.slots.capacity(), 16))
                .sum();
            charge.resize(held + unbound.capacity() as u64 * 4 + 1024)?;
        }
        Ok(Self {
            probe,
            shift,
            parts,
            unbound,
            _charge: charge,
        })
    }

    /// The build rows that hold `key`, in build order (none for a key not in the table).
    #[inline]
    pub(crate) fn keyed(&self, key: Id) -> &[u32] {
        let part = if self.shift == 64 {
            &self.parts[0]
        } else {
            &self.parts[(mix(key.0) >> self.shift) as usize]
        };
        match part.slots.get(&key) {
            Some(&(start, count)) => &part.rows[start as usize..(start + count) as usize],
            None => &[],
        }
    }

    /// The build rows that leave the key unbound, in build order.
    #[cfg(test)]
    pub(crate) fn unbound(&self) -> &[u32] {
        &self.unbound
    }

    /// How many distinct bound keys the build rows hold.
    pub(crate) fn keys(&self) -> usize {
        self.parts.iter().map(|part| part.slots.len()).sum()
    }

    /// How many partitions the table was built in.
    pub(crate) fn partitions(&self) -> usize {
        self.parts.len()
    }
}

impl Part {
    /// Group bound build rows in their original order.
    fn build(
        ctx: &Ctx,
        keys: &[Id],
        rows: impl ExactSizeIterator<Item = u32> + Clone,
    ) -> Result<Part> {
        let mut slots: IdMap<Id, (u32, u32)> =
            IdMap::with_capacity_and_hasher(rows.len(), Default::default());
        let mut slot_of: Vec<u32> = Vec::with_capacity(rows.len());
        // Slot zero is the start of the first group.
        let mut ends = vec![0u32];
        for (offset, row) in rows.clone().enumerate() {
            if offset.is_multiple_of(1024) {
                ctx.check()?;
            }
            let next = ends.len() as u32;
            let slot = slots.entry(keys[row as usize]).or_insert((next, 0)).0;
            if slot == next {
                ends.push(0);
            }
            ends[slot as usize] += 1;
            slot_of.push(slot);
        }
        // Turn the counts into write offsets. After scattering, each offset is the
        // end of its group, and the preceding offset is its start.
        let mut at = 0u32;
        for count in &mut ends[1..] {
            at += std::mem::replace(count, at);
        }
        let mut grouped = vec![0u32; at as usize];
        for (row, slot) in rows.zip(slot_of) {
            let next = &mut ends[slot as usize];
            grouped[*next as usize] = row;
            *next += 1;
        }
        for (slot, count) in slots.values_mut() {
            let start = ends[*slot as usize - 1];
            *count = ends[*slot as usize] - start;
            *slot = start;
        }
        Ok(Part {
            slots,
            rows: grouped,
        })
    }
}

/// The build side of a semi, anti or MINUS join on one shared variable. Such a join
/// asks only whether a build row matches, so the set holds each bound key once and
/// neither the rows of a key nor where they start. A build row that leaves the key
/// unbound is recorded as one flag, since every such row decides a probe row alike.
pub(crate) struct KeyMembers {
    /// The probe column that carries the key.
    probe: usize,
    /// The partition of a key is its mixed hash shifted right by this (64: one).
    shift: u32,
    parts: Vec<MemberSet>,
    /// Whether some build row leaves the key unbound.
    unbound: bool,
    _charge: Option<RetainedCharge>,
}

type MemberSet = HashSet<u64, IdBuildHasher>;

/// The bytes of a [`MemberSet`] made for `keys` keys: its header in the list of the
/// partitions, and its table with the buckets and control bytes that a small table
/// rounds up to.
fn member_bytes(keys: usize) -> u64 {
    use sparkles_budget::sizes::{table_bytes_for, table_capacity};
    (size_of::<MemberSet>() as u64)
        .saturating_add(table_bytes_for::<u64>(table_capacity(keys)) as u64)
}

impl KeyMembers {
    /// The set of the keys `keys`, one per build row, which probe column `probe` is
    /// compared with. A build side of [`PART_MIN`] rows or more is partitioned and built
    /// in parallel, as [`HashIndex`] is. The sets and the scattered keys are charged
    /// before they are allocated.
    pub(crate) fn new(ctx: &Ctx, keys: &[Id], probe: usize) -> Result<Self> {
        crate::sparql::table::row_end(keys.len())?;
        let n = keys.len();
        if n < PART_MIN {
            let charge = ctx.retained_charge(member_bytes(n))?;
            let mut unbound = false;
            let mut set = MemberSet::with_capacity_and_hasher(n, IdBuildHasher::default());
            for chunk in keys.chunks(4096) {
                ctx.check()?;
                for key in chunk {
                    if key.is_undef() {
                        unbound = true;
                    } else {
                        set.insert(key.0);
                    }
                }
            }
            return Ok(Self {
                probe,
                shift: 64,
                parts: vec![set],
                unbound,
                _charge: charge,
            });
        }
        let bits = (n / PART_ROWS).next_power_of_two().trailing_zeros().min(12);
        let shift = 64 - bits;
        let part_of = |key: Id| (mix(key.0) >> shift) as usize;
        // The scattered keys, and for each partition its count, bounds and set header.
        let scratch = (n as u64) * 8 + (128u64 << bits) + 1024;
        let mut charge = ctx.retained_charge(scratch)?;
        let mut unbound = false;
        // Where each partition starts, and after the last one the number of bound keys.
        let mut at = vec![0usize; (1 << bits) + 1];
        for chunk in keys.chunks(4096) {
            ctx.check()?;
            for key in chunk {
                if key.is_undef() {
                    unbound = true;
                } else {
                    at[part_of(*key) + 1] += 1;
                }
            }
        }
        let mut held = 1024 + (64u64 << bits);
        for part in 1..at.len() {
            held = held.saturating_add(member_bytes(at[part]));
            at[part] += at[part - 1];
        }
        if let Some(charge) = &mut charge {
            charge.resize(scratch.saturating_add(held))?;
        }
        let mut next = at.clone();
        let mut scattered = vec![0u64; at[1 << bits]];
        for chunk in keys.chunks(4096) {
            ctx.check()?;
            for key in chunk.iter().filter(|key| !key.is_undef()) {
                let slot = &mut next[part_of(*key)];
                scattered[*slot] = key.0;
                *slot += 1;
            }
        }
        drop(next);
        let parts = (0..1usize << bits)
            .into_par_iter()
            .map(|part| {
                let keys = &scattered[at[part]..at[part + 1]];
                let mut set =
                    MemberSet::with_capacity_and_hasher(keys.len(), IdBuildHasher::default());
                for chunk in keys.chunks(4096) {
                    ctx.check()?;
                    set.extend(chunk.iter().copied());
                }
                Ok(set)
            })
            .collect::<Result<Vec<_>>>()?;
        drop(scattered);
        drop(at);
        if let Some(charge) = &mut charge {
            charge.resize(held)?;
        }
        Ok(Self {
            probe,
            shift,
            parts,
            unbound,
            _charge: charge,
        })
    }

    /// Whether a build row binds the key to `key`, which is bound.
    #[inline]
    fn holds(&self, key: Id) -> bool {
        let part = if self.shift == 64 {
            &self.parts[0]
        } else {
            &self.parts[(mix(key.0) >> self.shift) as usize]
        };
        part.contains(&key.0)
    }

    /// Whether a join on `shared` in `mode` needs only the set: the mode keeps or drops
    /// a probe row by whether any build row matches it, and equality of the one shared
    /// variable decides that. The scope column of a MINUS is not a shared user variable,
    /// so a MINUS that shares nothing else removes no row and has no use for a set.
    pub(crate) fn decides(
        mode: Mode,
        shared: &[(usize, usize)],
        minus_skip: Option<usize>,
    ) -> bool {
        matches!(mode, Mode::Semi | Mode::Anti | Mode::Minus)
            && shared.len() == 1
            && minus_skip.is_none()
    }

    #[cfg(test)]
    pub(crate) fn bytes(&self) -> Option<u64> {
        self._charge.as_ref().map(RetainedCharge::bytes)
    }
}

/// A representative row and its multiplicity for each fully bound tuple.
/// Hash equality alone never establishes a match.
pub(in crate::sparql) struct Counts<A: Account>(Charged<hashbrown::HashTable<(usize, u64)>, A>);

impl<A: Account> Counts<A> {
    pub(in crate::sparql) fn new(
        ctx: &Ctx,
        table: &Table,
        shared: &[(usize, usize)],
        account: A,
    ) -> Result<Self> {
        let mut counts = Self(Charged::empty(account)?);
        let hash =
            |&(row, _): &(usize, u64)| tuple_hash(shared.iter().map(|&(_, b)| table.cols[b][row]));
        for row in 0..table.len {
            if row.is_multiple_of(4096) {
                ctx.check()?;
            }
            let entry = (row, 1);
            let h = hash(&entry);
            if let Some((_, n)) = counts.0.find_mut(h, |&(other, _)| {
                shared
                    .iter()
                    .all(|&(_, b)| table.cols[b][row] == table.cols[b][other])
            }) {
                // A multiplicity is bounded by the number of rows in this table.
                *n += 1;
            } else {
                counts.0.reserve(1, hash)?;
                counts.0.insert_reserved(h, entry, hash);
            }
        }
        Ok(counts)
    }

    pub(in crate::sparql) fn probe(
        &self,
        ctx: &Ctx,
        probe: &Table,
        build: &Table,
        shared: &[(usize, usize)],
    ) -> Result<u64> {
        let mut total = 0;
        for row in 0..probe.len {
            if row.is_multiple_of(4096) {
                ctx.check()?;
            }
            let h = tuple_hash(shared.iter().map(|&(p, _)| probe.cols[p][row]));
            if let Some(&(_, n)) = self.0.find(h, |&(other, _)| {
                shared
                    .iter()
                    .all(|&(p, b)| probe.cols[p][row] == build.cols[b][other])
            }) {
                total = super::add_product(total, n, 1)?;
            }
        }
        Ok(total)
    }
}

fn tuple_hash(ids: impl Iterator<Item = Id>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = crate::sparql::charged::IdHasher::default();
    for id in ids {
        id.0.hash(&mut h);
    }
    h.finish()
}

/// Rows indexed by the FILTER equality between two disjoint inputs.
pub(crate) struct EqualityIndex {
    rows: EqualityRows,
    /// A DISTINCT above the join observes only the probe side.
    witness: bool,
    _charge: Option<RetainedCharge>,
}

enum EqualityRows {
    /// One row per stored term, only for a semi-join decided by term identity.
    Membership(IdMap<Id, u32>),
    /// Candidate keys and the loose rows that require value comparison.
    Value(HashIndex, Vec<u32>),
    /// A lexical probe outside the admitted domain must see the whole build.
    Lexical(HashIndex, usize),
}

impl EqualityIndex {
    /// A bare equality can use membership if every bound build term is its own
    /// exact key. Only classify a repeated term once. A hash of a language
    /// string lives in the local space and never certifies term identity.
    fn membership(ctx: &Ctx, values: &[Id]) -> Result<Option<Self>> {
        use sparkles_budget::sizes::{table_bytes_for, table_capacity};
        let bytes = table_bytes_for::<(Id, u32)>(table_capacity(values.len()));
        let charge = ctx.retained_charge(bytes as u64)?;
        let mut rows = IdMap::with_capacity_and_hasher(values.len(), IdBuildHasher::default());
        for (row, &value) in values.iter().enumerate() {
            if row.is_multiple_of(1024) {
                ctx.check()?;
            }
            if !value.is_undef()
                && let std::collections::hash_map::Entry::Vacant(slot) = rows.entry(value)
            {
                if value.tag() == Tag::Local || eq_key(ctx, value)? != EqKey::Key(value) {
                    return Ok(None);
                }
                slot.insert(row as u32);
            }
        }
        Ok(Some(Self {
            rows: EqualityRows::Membership(rows),
            witness: true,
            _charge: charge,
        }))
    }

    /// Supply the condition only when a single accepted witness suffices.
    pub(crate) fn new(
        ctx: &Ctx,
        build: &Table,
        column: usize,
        probe: usize,
        witness: Option<&Expr>,
    ) -> Result<Self> {
        let values = &build.cols[column];
        crate::sparql::table::row_end(values.len())?;
        if let Some(Expr::Eq(a, b)) = witness
            && matches!((&**a, &**b), (Expr::Var(_), Expr::Var(_)))
            && let Some(index) = Self::membership(ctx, values)?
        {
            return Ok(index);
        }
        // The key of each row, unbound for a loose or unbound value, and the loose rows.
        let mut charge = ctx.retained_charge(values.len() as u64 * 12 + 1024)?;
        let mut keys = Vec::with_capacity(values.len());
        // Reserve exactly the worst-case number of loose rows. Geometric growth
        // can otherwise exceed the four bytes per row reserved alongside keys.
        let mut loose = Vec::with_capacity(values.len());
        for (row, &value) in values.iter().enumerate() {
            if row.is_multiple_of(1024) {
                ctx.check()?;
            }
            keys.push(match eq_key(ctx, value)? {
                EqKey::Key(k) => k,
                EqKey::Loose => {
                    loose.push(row as u32);
                    Id::UNDEF
                }
                EqKey::Unbound => Id::UNDEF,
            });
        }
        debug_assert!(charge.as_ref().is_none_or(|charge| {
            (keys.capacity() as u64 * 8 + loose.capacity() as u64 * 4) <= charge.bytes()
        }));
        let keyed = Table {
            vars: vec![0],
            cols: vec![keys],
            len: values.len(),
            sorted: Vec::new(),
        };
        let by_key = HashIndex::new(ctx, &keyed, 0, probe)?;
        // Free the temporary keys before a shrink can hold old and new loose
        // allocations together. Both fit within the original twelve-byte charge.
        drop(keyed);
        loose.shrink_to_fit();
        if let Some(charge) = &mut charge {
            charge.resize(loose.capacity() as u64 * 4 + 1024)?;
        }
        Ok(Self {
            rows: EqualityRows::Value(by_key, loose),
            witness: witness.is_some(),
            _charge: charge,
        })
    }

    fn lexical_key(ctx: &Ctx, value: Id) -> Result<Option<Id>> {
        use std::hash::Hasher;
        crate::sparql::exec::with_string_lexical(ctx, value, |lexical| {
            let mut h = rustc_hash::FxHasher::default();
            h.write(lexical.as_bytes());
            Ok(Id::new(crate::id::Tag::Local, h.finish()))
        })
    }

    /// Hash only lexical bytes. The parent filter still compares the
    /// original terms, including every collision. Decline mixed builds.
    pub(crate) fn lexical(
        ctx: &Ctx,
        build: &Table,
        column: usize,
        probe: usize,
    ) -> Result<Option<Self>> {
        let Some(_scratch) = ctx.try_charge_optional(build.len as u64 * 8) else {
            return Ok(None);
        };
        let mut keys = Vec::with_capacity(build.len);
        for (i, &v) in build.cols[column].iter().enumerate() {
            if i.is_multiple_of(1024) {
                ctx.check()?;
            }
            let Some(key) = Self::lexical_key(ctx, v)? else {
                return Ok(None);
            };
            keys.push(key);
        }
        Ok(Some(Self {
            rows: EqualityRows::Lexical(HashIndex::from_bound(ctx, &keys, probe)?, build.len),
            witness: false,
            _charge: None,
        }))
    }

    /// The build rows that probe value `value` may equal.
    #[inline]
    fn candidates<'a>(&'a self, ctx: &Ctx, value: Id) -> Result<Candidates<'a>> {
        Ok(match &self.rows {
            EqualityRows::Membership(rows) => {
                Candidates::Keyed(rows.get(&value).map_or(&[], std::slice::from_ref), &[])
            }
            EqualityRows::Lexical(by_key, rows) => match Self::lexical_key(ctx, value)? {
                Some(k) => Candidates::Keyed(by_key.keyed(k), &[]),
                None => Candidates::All(*rows),
            },
            EqualityRows::Value(by_key, rows) => match eq_key(ctx, value)? {
                EqKey::Unbound => Candidates::Keyed(&[], &[]),
                EqKey::Key(k) => Candidates::Keyed(by_key.keyed(k), &[]),
                EqKey::Loose => Candidates::Keyed(&[], rows),
            },
        })
    }

    pub(crate) fn is_lexical(&self) -> bool {
        matches!(self.rows, EqualityRows::Lexical(..))
    }

    /// The build rows whose value is loose.
    #[cfg(test)]
    pub(crate) fn loose(&self) -> &[u32] {
        match &self.rows {
            EqualityRows::Value(_, rows) => rows,
            _ => &[],
        }
    }

    #[cfg(test)]
    pub(crate) fn charge(&self) -> Option<&RetainedCharge> {
        self._charge.as_ref()
    }
}

/// The build rows a probe row may match: every build row, or the rows of its key and
/// then the rows that leave the key unbound.
#[derive(Clone, Copy)]
pub(super) enum Candidates<'a> {
    All(usize),
    Keyed(&'a [u32], &'a [u32]),
}

impl Candidates<'_> {
    #[inline]
    pub(super) fn len(&self) -> usize {
        match self {
            Candidates::All(n) => *n,
            Candidates::Keyed(keyed, unbound) => keyed.len() + unbound.len(),
        }
    }

    #[inline]
    pub(super) fn get(&self, k: usize) -> u32 {
        match self {
            Candidates::All(_) => k as u32,
            Candidates::Keyed(keyed, unbound) => match keyed.get(k) {
                Some(&row) => row,
                None => unbound[k - keyed.len()],
            },
        }
    }
}

/// Where a probe stands in its batch: the row being joined, the row the probe ends
/// before, how many of the row's candidates have been visited, and whether the row has
/// met a matching build row so far. A probe loop resumes from it when its room ran out.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Probe {
    pub row: usize,
    pub end: usize,
    pub offset: usize,
    pub matched: bool,
}

impl Probe {
    pub(crate) fn new(rows: std::ops::Range<usize>) -> Self {
        Self {
            row: rows.start,
            end: rows.end,
            offset: 0,
            matched: false,
        }
    }

    #[inline]
    fn advance(&mut self) {
        self.row += 1;
        self.offset = 0;
        self.matched = false;
    }
}

/// One probe batch against one build table: the mode, the shared variables as (probe
/// column, build column), and the index the build rows are found through, if any.
pub(crate) struct Join<'a> {
    pub mode: Mode,
    pub probe: &'a Table,
    pub build: &'a Table,
    pub shared: &'a [(usize, usize)],
    pub index: Option<&'a HashIndex>,
    /// The build keys of a semi, anti or MINUS join that [`KeyMembers::decides`]. It
    /// takes the place of `index`, and only [`Self::filter`] reads it.
    pub members: Option<&'a KeyMembers>,
    /// Columns to hash on demand for a composite index. The kernel rechecks
    /// all shared columns because distinct tuples can share a hash.
    pub probe_key_cols: Option<&'a [usize]>,
    /// A keyed join's equality: the probe column and the index of the build values.
    pub equality: Option<(usize, &'a EqualityIndex)>,
    /// Index in `shared` of an implicit active-graph partition column for scoped `MINUS`.
    /// That column must still agree on both sides, but does not count as a shared user
    /// variable in SPARQL's `MINUS` domain-intersection check.
    pub minus_skip: Option<usize>,
    /// A range/band join's sorted integer index of the build values.
    pub range: Option<&'a super::inequality::RangeIndex>,
}

impl Join<'_> {
    fn check_addresses(&self, at: &Probe) -> Result<()> {
        crate::sparql::table::row_end(at.end)?;
        crate::sparql::table::row_end(self.build.len)?;
        Ok(())
    }

    /// Whether a probe row's candidates need a test of the shared variables: when
    /// another shared variable than the key may disagree, or when there is no key.
    #[inline]
    fn checks(&self) -> bool {
        !self.shared.is_empty() && (self.shared.len() > 1 || self.index.is_none())
    }

    /// Whether probe row `p` and build row `b` agree on their shared variables, and for
    /// MINUS, whether they also bind a shared variable both.
    #[inline]
    pub(crate) fn compatible(&self, p: usize, b: usize) -> bool {
        let (probe, build) = (self.probe, self.build);
        let agree = self.shared.iter().all(|&(pc, bc)| {
            let (x, y) = (probe.cols[pc][p], build.cols[bc][b]);
            agree(x, y)
        });
        agree
            && (self.mode != Mode::Minus
                || self.shared.iter().enumerate().any(|(idx, &(pc, bc))| {
                    Some(idx) != self.minus_skip
                        && !probe.cols[pc][p].is_undef()
                        && !build.cols[bc][b].is_undef()
                }))
    }

    #[inline]
    fn candidates(&self, ctx: &Ctx, row: usize) -> Result<Candidates<'_>> {
        if let Some((p, equality)) = self.equality {
            return equality.candidates(ctx, self.probe.cols[p][row]);
        }
        if let Some(range) = self.range {
            return Ok(range.candidates(self.probe, row));
        }
        Ok(match self.index {
            Some(index) => {
                let key = if let Some(cols) = self.probe_key_cols {
                    composite_key(cols, |c| self.probe.cols[c][row])
                } else {
                    self.probe.cols[index.probe][row]
                };
                if key.is_undef() {
                    Candidates::All(self.build.len)
                } else {
                    Candidates::Keyed(index.keyed(key), &index.unbound)
                }
            }
            None => Candidates::All(self.build.len),
        })
    }

    /// Count compatible candidates directly, including wildcards on either
    /// side. A single indexed column needs no residual compatibility test.
    pub(crate) fn count(&self, ctx: &Ctx) -> Result<u64> {
        debug_assert_eq!(self.mode, Mode::Inner);
        if self.shared.is_empty() {
            return super::add_product(0, self.probe.len as u64, self.build.len as u64);
        }
        crate::sparql::table::row_end(self.build.len)?;
        let mut total = 0;
        for row in 0..self.probe.len {
            if row.is_multiple_of(1024) {
                ctx.check()?;
            }
            let candidates = self.candidates(ctx, row)?;
            let mut n = 0;
            if self.checks() {
                for i in 0..candidates.len() {
                    if i > 0 && i.is_multiple_of(4096) {
                        ctx.check()?;
                    }
                    n += u64::from(self.compatible(row, candidates.get(i) as usize));
                }
            } else {
                n = candidates.len() as u64;
            }
            total = super::add_product(total, n, 1)?;
        }
        Ok(total)
    }

    /// Inner and OPTIONAL joins without a condition: the pairs of the probe rows from
    /// `at`, at most `room` of them appended to `lp` and `rp`. An unmatched OPTIONAL row
    /// pairs with [`NO_ROW`]. `at` says where the next call continues.
    pub(crate) fn pairs(
        &self,
        ctx: &Ctx,
        at: &mut Probe,
        room: usize,
        lp: &mut Vec<u32>,
        rp: &mut Vec<u32>,
    ) -> Result<()> {
        let probe = self.probe;
        self.check_addresses(at)?;
        let optional = self.mode == Mode::Optional;
        let checks = self.checks();
        let limit = lp.len().saturating_add(room);
        if !checks
            && at.offset == 0
            && let Some(index) = self.index
            && index.unbound.is_empty()
        {
            // Every build row binds the key, so a bound probe row matches exactly the rows
            // of its key. Whole rows go into the pairs while they fit, written in place.
            let keys = &probe.cols[index.probe];
            let mut w = lp.len();
            lp.resize(limit, 0);
            rp.resize(limit, 0);
            let mut row = at.row;
            while row < at.end {
                if row.is_multiple_of(4096) {
                    ctx.check()?;
                }
                let key = keys[row];
                if key.is_undef() {
                    break;
                }
                let keyed = index.keyed(key);
                if keyed.is_empty() {
                    if optional {
                        if w == limit {
                            break;
                        }
                        lp[w] = row as u32;
                        rp[w] = NO_ROW;
                        w += 1;
                    }
                } else {
                    if keyed.len() > limit - w {
                        break;
                    }
                    for (i, &other) in keyed.iter().enumerate() {
                        lp[w + i] = row as u32;
                        rp[w + i] = other;
                    }
                    w += keyed.len();
                }
                row += 1;
            }
            lp.truncate(w);
            rp.truncate(w);
            at.row = row;
        }
        let mut steps = 0usize;
        while at.row < at.end && lp.len() < limit {
            if steps.is_multiple_of(1024) {
                ctx.check()?;
            }
            steps += 1;
            let row = at.row;
            let candidates = self.candidates(ctx, row)?;
            let n = candidates.len();
            if !checks && at.offset == 0 && n <= limit - lp.len() {
                // Every candidate matches and the whole row fits.
                match candidates {
                    Candidates::Keyed(keyed, unbound) => {
                        // Most keys have a row or two, which a copy call costs more for.
                        for &other in keyed.iter().chain(unbound) {
                            rp.push(other);
                        }
                    }
                    Candidates::All(all) => rp.extend(0..all as u32),
                }
                lp.extend(std::iter::repeat_n(row as u32, n));
                if n == 0 && optional {
                    if lp.len() == limit {
                        break;
                    }
                    lp.push(row as u32);
                    rp.push(NO_ROW);
                }
                at.advance();
                continue;
            }
            while at.offset < n && lp.len() < limit {
                if at.offset.is_multiple_of(1024) {
                    ctx.check()?;
                }
                let other = candidates.get(at.offset);
                at.offset += 1;
                if checks && !self.compatible(row, other as usize) {
                    continue;
                }
                at.matched = true;
                lp.push(row as u32);
                rp.push(other);
            }
            if at.offset < n {
                break;
            }
            if optional && !at.matched {
                if lp.len() == limit {
                    break;
                }
                lp.push(row as u32);
                rp.push(NO_ROW);
            }
            at.advance();
        }
        Ok(())
    }

    /// Joins with a condition: collect the compatible pairs of a chunk of probe rows,
    /// test the condition on their merged rows at once, then keep the pairs that pass
    /// and, in an OPTIONAL, extend each finished row that none of its pairs passed. A
    /// row's output is at most the larger of its visited candidates and one, which
    /// bounds the chunk by `room`. `columns` maps each of the merged row's variables
    /// `vars` to its probe and build columns. Returns how many candidate pairs the
    /// condition was tested on.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn condition(
        &self,
        ctx: &Ctx,
        at: &mut Probe,
        columns: &[(Option<usize>, Option<usize>)],
        vars: &[VarId],
        expression: &Expr,
        room: usize,
        lp: &mut Vec<u32>,
        rp: &mut Vec<u32>,
        warmup: Option<&mut Warmup>,
    ) -> Result<usize> {
        self.check_addresses(at)?;
        let witness = self.equality.is_some_and(|(_, index)| index.witness);
        if let Some((
            column,
            EqualityIndex {
                rows: EqualityRows::Membership(rows),
                ..
            },
        )) = self.equality
        {
            // Neither a candidate table nor a mask is needed. Each lookup
            // decides this probe, including misses and unbound values.
            debug_assert!(self.shared.is_empty() && self.mode == Mode::Inner);
            let before = lp.len();
            let end = at.end.min(at.row.saturating_add(room));
            for row in at.row..end {
                if row.is_multiple_of(1024) {
                    ctx.check()?;
                }
                if let Some(&other) = rows.get(&self.probe.cols[column][row]) {
                    lp.push(row as u32);
                    rp.push(other);
                }
            }
            at.row = end;
            return Ok(lp.len() - before);
        }
        let checks = self.checks();
        let max_rows = (at.end - at.row).min(room);
        let max_pairs = (at.end - at.row).saturating_mul(self.build.len).min(room);
        crate::sparql::table::row_end(max_pairs)?;
        let width = vars.len();
        let rows_bytes =
            (max_rows as u64).saturating_mul(std::mem::size_of::<(u32, u32, bool)>() as u64);
        let pair_bytes = (max_pairs as u64).saturating_mul(8);
        let merged_meta_bytes = (width as u64)
            .saturating_mul((std::mem::size_of::<VarId>() + std::mem::size_of::<Vec<Id>>()) as u64);
        let merged_data_bytes = (max_pairs as u64)
            .saturating_mul(width as u64)
            .saturating_mul(std::mem::size_of::<Id>() as u64);
        let mask_bytes = max_pairs as u64;
        let scratch_bytes = rows_bytes
            .saturating_add(pair_bytes)
            .saturating_add(merged_meta_bytes)
            .saturating_add(merged_data_bytes)
            .saturating_add(mask_bytes);
        // The candidate pairs, chunk row metadata, merged candidate table, and condition mask.
        let _scratch = ctx.charge(scratch_bytes)?;
        // The rows of the chunk: the row, its first pair, and whether all its candidates
        // were visited.
        let mut rows: Vec<(u32, u32, bool)> = Vec::new();
        rows.try_reserve_exact(max_rows)
            .map_err(|_| ctx.memory_exceeded(scratch_bytes))?;
        let (mut cl, mut cr): (Vec<u32>, Vec<u32>) = (Vec::new(), Vec::new());
        cl.try_reserve_exact(max_pairs)
            .map_err(|_| ctx.memory_exceeded(scratch_bytes))?;
        cr.try_reserve_exact(max_pairs)
            .map_err(|_| ctx.memory_exceeded(scratch_bytes))?;
        let carried = at.matched;
        let first_row = at.row;
        let mut used = 0usize;
        let mut steps = 0usize;
        'rows: while at.row < at.end && used < room {
            if steps.is_multiple_of(1024) {
                ctx.check()?;
            }
            steps += 1;
            let row = at.row;
            used += 1;
            let candidates = self.candidates(ctx, row)?;
            let n = candidates.len();
            let begin = cl.len() as u32;
            let mut visited = 0usize;
            while at.offset < n {
                if at.offset.is_multiple_of(1024) {
                    ctx.check()?;
                }
                let other = candidates.get(at.offset);
                if checks && !self.compatible(row, other as usize) {
                    at.offset += 1;
                    continue;
                }
                if visited >= 1 {
                    if used >= room {
                        rows.push((row as u32, begin, false));
                        break 'rows;
                    }
                    used += 1;
                }
                visited += 1;
                at.offset += 1;
                cl.push(row as u32);
                cr.push(other);
            }
            rows.push((row as u32, begin, true));
            at.row += 1;
            at.offset = 0;
        }
        // The merged candidate rows, and which of them pass the condition.
        let mut merged = Table::new(vars.to_vec());
        for col in &mut merged.cols {
            col.try_reserve_exact(cl.len())
                .map_err(|_| ctx.memory_exceeded(scratch_bytes))?;
        }
        gather(&mut merged, columns, self.probe, self.build, &cl, &cr);
        let pass = exec::condition_mask(ctx, &merged, expression, warmup)?;
        drop(merged);
        for (i, &(row, begin, complete)) in rows.iter().enumerate() {
            let end = rows.get(i + 1).map_or(cl.len() as u32, |next| next.1);
            let mut matched = carried && row as usize == first_row;
            for k in begin..end {
                if pass[k as usize] {
                    matched = true;
                    lp.push(row);
                    rp.push(cr[k as usize]);
                    if witness {
                        break;
                    }
                }
            }
            if complete {
                if !matched && self.mode == Mode::Optional {
                    lp.push(row);
                    rp.push(NO_ROW);
                }
                at.matched = false;
            } else if matched && witness {
                at.advance();
            } else {
                // The row continues in the next chunk.
                at.matched = matched;
            }
        }
        Ok(cl.len())
    }

    /// Semi, anti and MINUS joins: the probe rows from `at` that pass, at most `room` of
    /// them appended to `lp`. A row passes a semi join when a build row matches it, and
    /// the others when none does. A `deferred` join lists the rows that a build row
    /// matches whatever the mode keeps, because the build input is joined in several
    /// chunks and a probe row's verdict waits for the last one.
    pub(crate) fn filter(
        &self,
        ctx: &Ctx,
        at: &mut Probe,
        room: usize,
        deferred: bool,
        lp: &mut Vec<u32>,
    ) -> Result<()> {
        let keep_matched = self.mode == Mode::Semi || deferred;
        self.check_addresses(at)?;
        if let Some(members) = self.members {
            return self.filter_members(ctx, members, at, room, keep_matched, lp);
        }
        let tests = self.checks() || self.mode == Mode::Minus;
        let simple = !tests
            || (self.mode == Mode::Minus
                && self.minus_skip.is_none()
                && self.shared.len() == 1
                && self.index.is_some_and(|i| i.unbound.is_empty()));
        let limit = lp.len().saturating_add(room);
        let mut steps = 0usize;
        while at.row < at.end && lp.len() < limit {
            if steps.is_multiple_of(1024) {
                ctx.check()?;
            }
            steps += 1;
            let row = at.row;
            let candidates = self.candidates(ctx, row)?;
            let found = match candidates {
                // Every keyed build row binds the key, so it matches a bound probe key
                // and, for MINUS, shares that bound variable.
                Candidates::Keyed(keyed, unbound) if simple => {
                    !keyed.is_empty() || (!tests && !unbound.is_empty())
                }
                _ if !tests => candidates.len() > 0,
                _ => {
                    let mut hit = false;
                    for k in 0..candidates.len() {
                        if k & 1023 == 0 {
                            ctx.check()?;
                        }
                        if self.compatible(row, candidates.get(k) as usize) {
                            hit = true;
                            break;
                        }
                    }
                    hit
                }
            };
            if found == keep_matched {
                lp.push(row as u32);
            }
            at.advance();
        }
        Ok(())
    }
}

impl Join<'_> {
    /// [`Self::filter`] on the set of the build keys. An unbound key on either side is
    /// compatible with every row of the other side, which a semi or anti join counts as
    /// a match and a MINUS does not, since the two rows then bind no variable in common.
    fn filter_members(
        &self,
        ctx: &Ctx,
        members: &KeyMembers,
        at: &mut Probe,
        room: usize,
        keep_matched: bool,
        lp: &mut Vec<u32>,
    ) -> Result<()> {
        debug_assert!(KeyMembers::decides(self.mode, self.shared, self.minus_skip));
        let minus = self.mode == Mode::Minus;
        let any = !minus && members.unbound;
        let unbound_key = !minus && self.build.len > 0;
        let keys = &self.probe.cols[members.probe][..at.end];
        let limit = lp.len().saturating_add(room);
        let mut row = at.row;
        while row < at.end && lp.len() < limit {
            ctx.check()?;
            // A chunk lists at most one row per probe row, so it fits the room.
            let end = at.end.min(row + (limit - lp.len()).min(4096));
            for (i, &key) in keys[row..end].iter().enumerate() {
                let found = if key.is_undef() {
                    unbound_key
                } else {
                    any || members.holds(key)
                };
                if found == keep_matched {
                    lp.push((row + i) as u32);
                }
            }
            row = end;
        }
        *at = Probe {
            row,
            end: at.end,
            offset: 0,
            matched: false,
        };
        Ok(())
    }
}

/// Compute a composite hash key across `cols`, returning `Id::UNDEF` if any column is
/// unbound and remapping any hash that collides with `Id::UNDEF`.
#[inline]
pub(crate) fn composite_key(cols: &[usize], get: impl Fn(usize) -> Id) -> Id {
    use std::hash::{Hash, Hasher};
    let mut h = rustc_hash::FxHasher::default();
    for &c in cols {
        let id = get(c);
        if id.is_undef() {
            return Id::UNDEF;
        }
        id.0.hash(&mut h);
    }
    let raw = h.finish();
    if raw == Id::UNDEF.0 {
        Id(raw ^ 1)
    } else {
        Id(raw)
    }
}

/// Whether `error` is a memory budget that a query with spill answers by spilling.
pub(crate) fn spills(ctx: &Ctx, error: &Error) -> bool {
    ctx.spill.is_some() && crate::sparql::ctx::is_memory_refusal(error)
}

/// Natural join compatibility on a shared variable. MINUS additionally
/// requires a non-scope variable bound on both sides.
#[inline]
pub(crate) fn agree(left: Id, right: Id) -> bool {
    left == right || left.is_undef() || right.is_undef()
}

/// A bound probe value wins. Read the build lazily since an OPTIONAL
/// extension has no build row.
#[inline]
pub(crate) fn coalesce(left: Id, right: impl FnOnce() -> Id) -> Id {
    if left.is_undef() { right() } else { left }
}

pub(crate) fn unbound_count(ctx: &Ctx, column: &[Id]) -> Result<usize> {
    let mut count = 0;
    for chunk in column.chunks(4096) {
        ctx.check()?;
        count += chunk.iter().filter(|x| x.is_undef()).count();
    }
    Ok(count)
}

/// Append the rows of the pairs `lp` and `rp` to `out`, one column at a time. A probe
/// value that is unbound takes the build row's value, and [`NO_ROW`] binds none.
pub(crate) fn gather(
    out: &mut Table,
    columns: &[(Option<usize>, Option<usize>)],
    probe: &Table,
    build: &Table,
    lp: &[u32],
    rp: &[u32],
) {
    for (column, &(p, b)) in out.cols.iter_mut().zip(columns) {
        match (p, b) {
            (Some(p), Some(b)) => {
                let (pc, bc) = (&probe.cols[p], &build.cols[b]);
                column.extend(lp.iter().zip(rp).map(|(&l, &r)| {
                    let value = pc[l as usize];
                    coalesce(value, || {
                        if r == NO_ROW {
                            Id::UNDEF
                        } else {
                            bc[r as usize]
                        }
                    })
                }));
            }
            (Some(p), None) => {
                let pc = &probe.cols[p];
                column.extend(lp.iter().map(|&l| pc[l as usize]));
            }
            (None, Some(b)) => {
                let bc = &build.cols[b];
                column.extend(rp.iter().map(|&r| {
                    if r == NO_ROW {
                        Id::UNDEF
                    } else {
                        bc[r as usize]
                    }
                }));
            }
            (None, None) => column.extend(std::iter::repeat_n(Id::UNDEF, lp.len())),
        }
    }
    out.len += lp.len();
}

/// The columns of `vars` on a probe and a build side, for [`gather`].
pub(crate) fn columns(
    vars: &[VarId],
    probe: &[VarId],
    build: &[VarId],
) -> Vec<(Option<usize>, Option<usize>)> {
    vars.iter()
        .map(|v| {
            (
                probe.iter().position(|x| x == v),
                build.iter().position(|x| x == v),
            )
        })
        .collect()
}

/// The build column to key on, as (probe column, build column): the shared column that
/// the probe binds in every row and the build leaves unbound least often, or the one
/// the build leaves unbound least often when the probe leaves every shared column
/// unbound somewhere. `None` when every build row leaves each shared column unbound, or
/// when no variable is shared, so that every probe row visits every build row.
pub(crate) fn key_column(
    ctx: &Ctx,
    probe: &Table,
    build: &Table,
    shared: &[(usize, usize)],
) -> Result<Option<(usize, usize)>> {
    let mut best: Option<((usize, usize), (bool, usize))> = None;
    for &(p, b) in shared {
        ctx.check()?;
        let n = unbound_count(ctx, &build.cols[b])?;
        if n == build.len {
            continue;
        }
        let rank = (unbound_count(ctx, &probe.cols[p])? > 0, n);
        if best.is_none_or(|(_, r)| rank < r) {
            best = Some(((p, b), rank));
        }
        if rank == (false, 0) {
            break;
        }
    }
    Ok(best.map(|(key, _)| key))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Store, StoreOptions};
    use std::sync::Arc;

    #[test]
    fn identity_indexes_hold_only_stored_terms_that_equal_themselves() {
        use oxrdf::{Literal, NamedNode, Term};
        let store = Store::in_memory(StoreOptions::default());
        let terms = [
            Term::from(Literal::new_simple_literal("a")),
            Literal::new_language_tagged_literal("a", "en")
                .unwrap()
                .into(),
            Literal::new_typed_literal("a", NamedNode::new("urn:t").unwrap()).into(),
            NamedNode::new("urn:a").unwrap().into(),
        ];
        let data = terms.iter().map(|t| format!("<urn:s> <urn:p> {t} .\n"));
        store
            .load(&[crate::io::Source::from_bytes(
                data.collect::<String>().into_bytes(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let ctx = Ctx::new(store.snapshot());
        let [plain, tagged, other, iri] =
            terms.map(|t| ctx.snap.lookup_term(&t).expect("a stored term"));
        let one = Id::from_i64(1).unwrap();
        let equality = Expr::Eq(Box::new(Expr::Var(0)), Box::new(Expr::Var(1)));
        let both = Expr::And(Box::new(equality.clone()), Box::new(equality.clone()));
        for (values, identity) in [
            (vec![plain, iri, Id::UNDEF, other, plain], true),
            (vec![plain, tagged], false),
            (vec![plain, one], false),
            (
                vec![
                    plain,
                    ctx.intern_value(&crate::sparql::value::Value::Str("local".into())),
                ],
                false,
            ),
        ] {
            let build = Table {
                vars: vec![1],
                len: values.len(),
                cols: vec![values.clone()],
                sorted: Vec::new(),
            };
            let index = EqualityIndex::new(&ctx, &build, 0, 0, Some(&equality)).unwrap();
            assert_eq!(
                matches!(index.rows, EqualityRows::Membership(_)),
                identity,
                "{values:?}"
            );
            let residual = EqualityIndex::new(&ctx, &build, 0, 0, Some(&both)).unwrap();
            assert!(!matches!(residual.rows, EqualityRows::Membership(_)));
            let found = |v| {
                let c = index.candidates(&ctx, v).unwrap();
                (0..c.len()).map(|k| c.get(k)).collect::<Vec<_>>()
            };
            assert!(found(Id::UNDEF).is_empty());
            for (row, &v) in values.iter().enumerate().filter(|(_, v)| !v.is_undef()) {
                if identity {
                    assert_eq!(
                        found(v),
                        [values.iter().position(|&x| x == v).unwrap() as u32]
                    );
                } else {
                    assert!(found(v).contains(&(row as u32)), "{v:?}");
                }
            }
            assert_eq!(found(one).is_empty(), !values.contains(&one));
        }
    }

    #[test]
    fn membership_admits_rounded_capacity_and_releases_it_on_every_exit() {
        use sparkles_budget::sizes::table_bytes_for;
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[crate::io::Source::from_bytes(
                b"<urn:s> <urn:p> <urn:o> .".to_vec(),
                oxrdfio::RdfFormat::NTriples,
                None,
            )])
            .unwrap();
        let iri = store.snapshot().lookup_iri("urn:s").unwrap();
        let equality = Expr::Eq(Box::new(Expr::Var(0)), Box::new(Expr::Var(1)));
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 1 << 20;
        ctx.enable_cursor_accounting().unwrap();
        let ctx = ctx.into_shared();
        let live = ctx.live_bytes();
        // Even repeated keys reserve for the whole input. Check both sides
        // of the small-table and 7/8 load-factor growth boundaries.
        for len in [1, 3, 4, 7, 8, 14, 15, 112, 113] {
            let mut build = Table::new(vec![1]);
            for _ in 0..len {
                build.push_row(&[iri]);
            }
            let index = EqualityIndex::new(&ctx, &build, 0, 0, Some(&equality)).unwrap();
            let EqualityRows::Membership(rows) = &index.rows else {
                panic!("expected membership for stored IRIs");
            };
            let bytes = table_bytes_for::<(Id, u32)>(rows.capacity()) as u64;
            assert_eq!(index.charge().unwrap().bytes(), bytes);
            assert_eq!(ctx.live_bytes(), live + bytes);
            drop(index);
            assert_eq!(ctx.live_bytes(), live);

            let held = ctx.charge(ctx.mem_limit - live - bytes + 1).unwrap();
            assert!(matches!(
                EqualityIndex::new(&ctx, &build, 0, 0, Some(&equality)),
                Err(ref error) if crate::sparql::ctx::is_memory_refusal(error)
            ));
            assert_eq!(ctx.live_bytes(), live + held.bytes());
            drop(held);

            // A loose final key discards the partially populated map before
            // the value index starts building.
            build.cols[0][len - 1] = Id::from_i64(1).unwrap();
            assert!(
                EqualityIndex::membership(&ctx, &build.cols[0])
                    .unwrap()
                    .is_none()
            );
            assert_eq!(ctx.live_bytes(), live);
            let fallback = EqualityIndex::new(&ctx, &build, 0, 0, Some(&equality)).unwrap();
            assert!(matches!(fallback.rows, EqualityRows::Value(..)));
            drop(fallback);
            assert_eq!(ctx.live_bytes(), live);
        }
    }

    #[test]
    fn bound_index_groups_build_rows_in_order() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let [a, b, missing] = [1, 2, 3].map(|n| Id::from_i64(n).unwrap());
        let empty = HashIndex::from_bound(&ctx, &[], 2).unwrap();
        assert_eq!(empty.keys(), 0);
        assert!(empty.keyed(a).is_empty());
        assert!(empty.unbound().is_empty());
        let index = HashIndex::from_bound(&ctx, &[b, a, b, b, a], 2).unwrap();
        assert_eq!(index.probe, 2);
        assert_eq!(index.partitions(), 1);
        assert_eq!(index.keys(), 2);
        assert!(index.unbound().is_empty());
        assert_eq!(index.keyed(a), &[1, 4]);
        assert_eq!(index.keyed(b), &[0, 2, 3]);
        assert!(index.keyed(missing).is_empty());
    }

    #[cfg(debug_assertions)]
    #[test]
    #[should_panic(expected = "a bound hash key cannot be UNDEF")]
    fn bound_index_asserts_that_every_key_is_bound() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let _ = HashIndex::from_bound(&ctx, &[Id::UNDEF], 0);
    }

    #[test]
    fn equality_index_covers_loose_rows_across_vector_growth_boundaries() {
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.mem_limit = 16 << 20;
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        for len in [65_536, 65_537] {
            let mut build = Table::new(vec![0]);
            for row in 0..len {
                build.push_row(&[Id::from_i64(row as i64).unwrap()]);
            }
            // Building the index also checks that every temporary allocation
            // fits its charge before the temporary keys have been dropped.
            let index = EqualityIndex::new(&ctx, &build, 0, 0, None).unwrap();
            assert_eq!(index.loose().len(), len);
            assert_eq!(index.charge().unwrap().bytes(), len as u64 * 4 + 1024);
        }
    }

    /// A partitioned table finds the same rows as a table of one partition, with the
    /// unbound rows kept apart in build order.
    #[test]
    fn partitioned_tables_find_every_key_and_keep_unbound_rows_apart() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let n = PART_MIN + 1000;
        let mut build = Table::new(vec![0]);
        for row in 0..n {
            let key = if row % 97 == 0 {
                Id::UNDEF
            } else {
                Id::from_i64((row % 5000) as i64).unwrap()
            };
            build.push_row(&[key]);
        }
        let index = HashIndex::new(&ctx, &build, 0, 0).unwrap();
        assert!(index.partitions() > 1);
        assert_eq!(index.keys(), 5000);
        let unbound: Vec<u32> = (0..n as u32).filter(|r| r % 97 == 0).collect();
        assert_eq!(index.unbound(), &unbound[..]);
        for key in [0i64, 1, 4999, 5000, 12345] {
            let expected: Vec<u32> = (0..n as u32)
                .filter(|&r| r % 97 != 0 && (r % 5000) as i64 == key)
                .collect();
            assert_eq!(
                index.keyed(Id::from_i64(key).unwrap()),
                &expected[..],
                "{key}"
            );
        }
    }

    /// The rows a filtering join lists, read `room` rows at a time.
    fn filtered(ctx: &Ctx, join: &Join, room: usize, deferred: bool) -> Vec<u32> {
        let mut at = Probe::new(0..join.probe.len);
        let mut rows = Vec::new();
        while at.row < join.probe.len {
            let before = rows.len();
            join.filter(ctx, &mut at, room, deferred, &mut rows)
                .unwrap();
            assert!(rows.len() - before <= room);
        }
        rows
    }

    /// The set of the build keys decides every probe row as the index with the rows of
    /// each key does, and as a comparison with every build row does: with repeated keys,
    /// keys that either side leaves unbound, one partition and several, and any room.
    #[test]
    fn a_key_set_filters_as_the_index_of_rows_does() {
        let store = Store::in_memory(StoreOptions::default());
        let ctx = Ctx::new(store.snapshot());
        let id = |i: usize| Id::from_i64(i as i64).unwrap();
        let column = |keys: Vec<Id>| Table {
            vars: vec![0],
            len: keys.len(),
            cols: vec![keys],
            sorted: Vec::new(),
        };
        let shared = [(0, 0)];
        for (rows, distinct) in [(1, 1), (700, 90), (PART_MIN + 1000, 5000)] {
            for holes in [false, true] {
                let build = column(
                    (0..rows)
                        .map(|i| {
                            if holes && i % 97 == 0 {
                                Id::UNDEF
                            } else {
                                id(i % distinct * 2)
                            }
                        })
                        .collect(),
                );
                let probe = column(
                    (0..3000)
                        .map(|i| {
                            if i % 53 == 0 {
                                Id::UNDEF
                            } else {
                                id(i * 7 % 11_000)
                            }
                        })
                        .collect(),
                );
                let index = HashIndex::new(&ctx, &build, 0, 0).unwrap();
                let members = KeyMembers::new(&ctx, &build.cols[0], 0).unwrap();
                assert_eq!(members.parts.len(), index.partitions());
                for mode in [Mode::Semi, Mode::Anti, Mode::Minus] {
                    assert!(KeyMembers::decides(mode, &shared, None));
                    let join = |index, members| Join {
                        mode,
                        probe: &probe,
                        build: &build,
                        shared: &shared,
                        index,
                        members,
                        probe_key_cols: None,
                        equality: None,
                        minus_skip: None,
                        range: None,
                    };
                    for deferred in [false, true] {
                        let case = format!("{mode:?} {rows} holes {holes} deferred {deferred}");
                        let expected =
                            filtered(&ctx, &join(Some(&index), None), PROBE_PIECE, deferred);
                        if rows <= 700 {
                            let scan = filtered(&ctx, &join(None, None), PROBE_PIECE, deferred);
                            assert_eq!(scan, expected, "{case}");
                        }
                        for room in [1, 7, 5000] {
                            let keyed = filtered(&ctx, &join(None, Some(&members)), room, deferred);
                            assert_eq!(keyed, expected, "{case} room {room}");
                        }
                    }
                }
            }
        }
        // Several shared variables, or the scope of a MINUS alone, need the rows.
        assert!(!KeyMembers::decides(Mode::Semi, &[(0, 0), (1, 1)], None));
        assert!(!KeyMembers::decides(Mode::Minus, &shared, Some(0)));
        assert!(!KeyMembers::decides(Mode::Inner, &shared, None));
        assert!(!KeyMembers::decides(Mode::Optional, &shared, None));
    }

    /// The charge of a set covers its table and its header at every size, also where a
    /// small table rounds up to eight buckets.
    #[test]
    fn a_small_key_set_charges_its_header_and_rounded_buckets() {
        use sparkles_budget::sizes::table_bytes_for;
        let store = Store::in_memory(StoreOptions::default());
        let mut ctx = Ctx::new(store.snapshot());
        ctx.enable_cursor_accounting().unwrap();
        let ctx = Arc::new(ctx);
        ctx.attach_owner();
        for rows in 0..=130usize {
            let keys: Vec<Id> = (0..rows).map(|i| Id::from_i64(i as i64).unwrap()).collect();
            let members = KeyMembers::new(&ctx, &keys, 0).unwrap();
            assert_eq!(members.parts.len(), 1);
            let set = &members.parts[0];
            let allocated = size_of::<MemberSet>() + table_bytes_for::<u64>(set.capacity());
            assert!(
                members.bytes().unwrap() >= allocated as u64,
                "{rows} keys: {:?} for {allocated}",
                members.bytes()
            );
        }
    }

    /// The set holds and reserves less than the index over the same keys, answers under a
    /// budget that refuses the index, returns what it charged, and stops when cancelled.
    #[test]
    fn a_key_set_takes_less_memory_than_the_index_of_rows() {
        for rows in [60_000usize, PART_MIN + 1000] {
            let keys: Vec<Id> = (0..rows).map(|i| Id::from_i64(i as i64).unwrap()).collect();
            let context = |limit: u64| {
                let store = Store::in_memory(StoreOptions::default());
                let mut ctx = Ctx::new(store.snapshot());
                ctx.mem_limit = limit;
                ctx.enable_cursor_accounting().unwrap();
                let ctx = Arc::new(ctx);
                ctx.attach_owner();
                ctx
            };
            let (a, b) = (context(1 << 30), context(1 << 30));
            let index = HashIndex::from_keys(&a, &keys, 0).unwrap();
            let live = b.live_bytes();
            let members = KeyMembers::new(&b, &keys, 0).unwrap();
            let held = index._charge.as_ref().unwrap().bytes();
            assert!(
                members.bytes().unwrap() * 3 < held * 2,
                "{rows} keys: {:?} against {held}",
                members.bytes()
            );
            let allocated: u64 = members
                .parts
                .iter()
                .map(|set| map_bytes(set.capacity(), 8))
                .sum();
            assert!(allocated <= members.bytes().unwrap());
            assert!(b.mem_peak() < a.mem_peak());
            drop(members);
            assert_eq!(b.live_bytes(), live);

            let tight = context((a.mem_peak() + b.mem_peak()) / 2);
            assert!(HashIndex::from_keys(&tight, &keys, 0).is_err());
            assert!(KeyMembers::new(&tight, &keys, 0).is_ok());
            let refused = context(b.mem_peak() / 2);
            let live = refused.live_bytes();
            assert!(matches!(
                KeyMembers::new(&refused, &keys, 0),
                Err(ref error) if crate::sparql::ctx::is_memory_refusal(error)
            ));
            assert_eq!(refused.live_bytes(), live);

            b.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(KeyMembers::new(&b, &keys, 0).is_err());
        }
    }
}
