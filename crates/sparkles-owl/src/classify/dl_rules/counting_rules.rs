//! Dispatch counting premises in the order of the original rule tables.

use super::super::dl_clause::checked_hash_table_bytes;
use super::super::index::{Ex, Index, POLL_CHANGED, Role, Roles};
use super::super::{Error, numeric};
use super::DlIx;
use rustc_hash::FxHashMap;
use std::ops::Range;
use std::sync::Arc;

const SMALL_TABLE: usize = 4;
/// The fewest rows of a rooted counting table that the rooted rules read through an
/// index. A rooted run whose tables are all shorter builds no dispatch tables and
/// keeps every scan. The rooted rules still charge each skipped row, so an index pays
/// only when it skips many row tests. Item 1535's padded sweep found no consistent
/// gain at 49 rows and a gain in every round from 129 to 513 rows.
pub(in crate::classify) const ROOTED_DISPATCH_ROWS: usize = 128;
const MERGE_BUCKETS: usize = 8;
const SUPERROLE_PROBES: usize = 32;

/// One posting per row, grouped by required role. Each bucket is in
/// row order. The index holds no copies of rules or superrole closures.
#[derive(Default)]
struct Buckets {
    ranges: FxHashMap<u32, Range<u32>>,
    rows: Vec<u32>,
}

impl Buckets {
    const ENTRY_BYTES: usize = size_of::<(u32, Range<u32>)>();

    fn bound(rows: usize, keys: usize) -> Option<usize> {
        if rows <= SMALL_TABLE {
            return Some(0);
        }
        u32::try_from(rows).ok()?;
        checked_hash_table_bytes(keys.min(rows), Self::ENTRY_BYTES)?
            .checked_add(rows.checked_mul(size_of::<u32>())?)
    }

    fn bytes(&self) -> usize {
        checked_hash_table_bytes(self.ranges.capacity(), Self::ENTRY_BYTES)
            .unwrap_or(usize::MAX)
            .saturating_add(self.rows.capacity() * size_of::<u32>())
    }

    fn logical_bytes(&self) -> usize {
        self.ranges.len() * Self::ENTRY_BYTES + self.rows.len() * size_of::<u32>()
    }

    fn try_build(
        keys: impl Iterator<Item = Option<u32>> + Clone,
        len: usize,
        max_keys: usize,
        tick: &mut impl FnMut() -> Result<(), Error>,
    ) -> Result<Option<Self>, Error> {
        if len <= SMALL_TABLE {
            return Ok(Some(Self::default()));
        }
        let mut buckets = Self::default();
        let max_keys = max_keys.min(len);
        if buckets.ranges.try_reserve(max_keys).is_err() {
            return Ok(None);
        }
        for key in keys.clone() {
            tick()?;
            let Some(key) = key else { continue };
            if let Some(range) = buckets.ranges.get_mut(&key) {
                range.end += 1;
            } else {
                if buckets.ranges.len() == max_keys {
                    return Ok(None);
                }
                buckets.ranges.insert(key, 0..1);
            }
        }
        let mut end = 0;
        for range in buckets.ranges.values_mut() {
            tick()?;
            let count = range.end;
            *range = end..end;
            end += count;
        }
        let len = end as usize;
        if buckets.rows.try_reserve_exact(len).is_err() {
            return Ok(None);
        }
        for _ in 0..len {
            tick()?;
            buckets.rows.push(0);
        }
        for (row, key) in keys.enumerate() {
            tick()?;
            if let Some(key) = key {
                let range = buckets.ranges.get_mut(&key).expect("counted bucket");
                buckets.rows[range.end as usize] = row as u32;
                range.end += 1;
            }
        }
        Ok(Some(buckets))
    }

    fn get(&self, key: u32) -> &[u32] {
        self.ranges
            .get(&key)
            .map_or(&[], |r| &self.rows[r.start as usize..r.end as usize])
    }
}

/// The rooted tables are empty outside a rooted run. Rooted qualifier rows are keyed
/// by their own role and rooted maximum rows also by their holder, since the rooted
/// rules test `S ⊑ R` and `A = guard` where the ordinary rules test the inverse.
pub(super) struct CountingRules {
    maxima: Buckets,
    lazy: Buckets,
    qualifiers: Buckets,
    rooted_qualifiers: Buckets,
    guards: Buckets,
}

impl CountingRules {
    fn tables(&self) -> [&Buckets; 5] {
        [
            &self.maxima,
            &self.lazy,
            &self.qualifiers,
            &self.rooted_qualifiers,
            &self.guards,
        ]
    }

    pub(super) fn bytes(&self) -> usize {
        self.tables()
            .into_iter()
            .fold(size_of::<Self>(), |bytes, table| {
                bytes.saturating_add(table.bytes())
            })
    }

    pub(super) fn logical_bytes(&self) -> usize {
        self.tables()
            .into_iter()
            .fold(size_of::<Self>(), |bytes, table| {
                bytes.saturating_add(table.logical_bytes())
            })
    }
}

impl DlIx {
    pub(in crate::classify) fn needs_counting_rules(&self) -> bool {
        let least = if self.root.is_some() {
            ROOTED_DISPATCH_ROWS
        } else {
            SMALL_TABLE + 1
        };
        self.counting
            && [self.atmosts.len(), self.lazy.len(), self.quals.len()]
                .into_iter()
                .any(|len| len >= least)
    }

    /// Whether the rooted rules read a table of `len` rows through its index: in a
    /// rooted run whose dispatch tables were admitted, for a table of at least
    /// [`ROOTED_DISPATCH_ROWS`] rows.
    pub(in crate::classify) fn rooted_dispatch(&self, len: usize) -> bool {
        #[cfg(test)]
        if scan_only::get() {
            return false;
        }
        self.root.is_some() && len >= ROOTED_DISPATCH_ROWS && self.counting_rules.is_some()
    }

    /// Build after the required index and report are live, with both included in
    /// the budget baseline. An unadmitted optional table leaves the original
    /// scan available. Cancellation still propagates to the caller.
    pub(in crate::classify) fn build_counting_rules(
        &mut self,
        roles: &Roles,
        budget: &Arc<numeric::Budget>,
    ) -> Result<(), Error> {
        let nm = self.atmosts.len();
        let nl = self.lazy.len();
        let nq = self.quals.len();
        let ordinary_roles = roles.sup.len();
        let all_roles = ordinary_roles.saturating_add(nq);
        // A rooted run also reads long qualifier tables by their own role and long
        // maximum tables by holder.
        let rooted = |len| self.root.is_some() && len >= ROOTED_DISPATCH_ROWS;
        let rq = if rooted(nq) { nq } else { 0 };
        let rg = if rooted(nm) { nm } else { 0 };
        let bound = [
            (nm, all_roles),
            (nl, all_roles),
            (nq, ordinary_roles),
            (rq, ordinary_roles),
            (rg, rg),
        ]
        .into_iter()
        .try_fold(size_of::<CountingRules>(), |bytes, (rows, keys)| {
            bytes.checked_add(Buckets::bound(rows, keys)?)
        });
        let Some(bound) = bound else { return Ok(()) };
        let reservation = match budget.reserve(bound) {
            Ok(reservation) => reservation,
            Err(Error::Memory { .. }) => return Ok(()),
            Err(err) => return Err(err),
        };
        let mut work = 0;
        let mut tick = || {
            work += 1;
            if work == POLL_CHANGED {
                work = 0;
                budget.poll()?;
            }
            Ok(())
        };
        let Some(maxima) = Buckets::try_build(
            self.atmosts.iter().map(|&(_, _, role)| Some(role)),
            nm,
            all_roles,
            &mut tick,
        )?
        else {
            return Ok(());
        };
        let Some(lazy) = Buckets::try_build(
            self.lazy.iter().map(|&(_, _, role, _)| Some(role)),
            nl,
            all_roles,
            &mut tick,
        )?
        else {
            return Ok(());
        };
        let Some(qualifiers) = Buckets::try_build(
            self.quals.iter().map(|&(role, _)| roles.inv(role)),
            nq,
            ordinary_roles,
            &mut tick,
        )?
        else {
            return Ok(());
        };
        let Some(rooted_qualifiers) = Buckets::try_build(
            self.quals[..rq].iter().map(|&(role, _)| Some(role)),
            rq,
            ordinary_roles,
            &mut tick,
        )?
        else {
            return Ok(());
        };
        let Some(guards) = Buckets::try_build(
            self.atmosts[..rg].iter().map(|&(guard, _, _)| Some(guard)),
            rg,
            rg,
            &mut tick,
        )?
        else {
            return Ok(());
        };
        let rules = Box::new(CountingRules {
            maxima,
            lazy,
            qualifiers,
            rooted_qualifiers,
            guards,
        });
        reservation.retain(Some(rules.bytes()))?;
        self.counting_rules = Some(rules);
        Ok(())
    }

    pub(super) fn maxima_for_role(&self, ix: &Index, role: Role) -> RuleRows<'_> {
        self.role_rows(
            ix,
            self.counting_rules.as_ref().map(|rules| &rules.maxima),
            self.atmosts.len(),
            role,
        )
    }

    pub(super) fn qualifiers_for_role(&self, ix: &Index, role: Role) -> RuleRows<'_> {
        self.role_rows(
            ix,
            self.counting_rules.as_ref().map(|rules| &rules.qualifiers),
            self.quals.len(),
            role,
        )
    }

    /// The rooted qualifier rows whose role `r` can satisfy `S ⊑ r` for `role = S`.
    /// A rooted qualifier table shorter than [`ROOTED_DISPATCH_ROWS`] is scanned.
    pub(in crate::classify) fn rooted_qualifiers_for_role(
        &self,
        ix: &Index,
        role: Role,
    ) -> RuleRows<'_> {
        if !self.rooted_dispatch(self.quals.len()) {
            return RuleRows::Scan;
        }
        self.role_rows(
            ix,
            self.counting_rules
                .as_ref()
                .map(|rules| &rules.rooted_qualifiers),
            self.quals.len(),
            role,
        )
    }

    /// The rooted maximum rows whose holder is `guard`.
    pub(in crate::classify) fn maxima_for_guard(&self, guard: Ex) -> RuleRows<'_> {
        match self.counting_rules.as_ref() {
            Some(rules) if self.rooted_dispatch(self.atmosts.len()) => {
                RuleRows::Posting(rules.guards.get(guard).iter())
            }
            _ => RuleRows::Scan,
        }
    }

    /// The rooted maximum rows whose role can be met by a premise with role `role`.
    pub(in crate::classify) fn rooted_maxima_for_role(
        &self,
        ix: &Index,
        role: Role,
    ) -> RuleRows<'_> {
        if !self.rooted_dispatch(self.atmosts.len()) {
            return RuleRows::Scan;
        }
        self.maxima_for_role(ix, role)
    }

    pub(super) fn lazy_for_role(&self, ix: &Index, role: Role) -> RuleRows<'_> {
        self.role_rows(
            ix,
            self.counting_rules.as_ref().map(|rules| &rules.lazy),
            self.lazy.len(),
            role,
        )
    }

    fn role_rows<'a>(
        &self,
        ix: &Index,
        table: Option<&'a Buckets>,
        len: usize,
        role: Role,
    ) -> RuleRows<'a> {
        let scan = RuleRows::Scan;
        #[cfg(test)]
        if scan_only::get() {
            return scan;
        }
        let Some(table) = table.filter(|_| len > SMALL_TABLE) else {
            return scan;
        };
        // The real closure is sorted, unique and reflexive. Synthetic roles
        // and IDs with no closure row match only themselves.
        let supers = ix.roles.sup.get(role as usize).map(Vec::as_slice);
        let supers = supers
            .filter(|supers| role < self.base && !supers.is_empty())
            .unwrap_or(std::slice::from_ref(&role));
        if supers.len() >= len || supers.len() > SUPERROLE_PROBES {
            return scan;
        }
        if let [key] = *supers {
            return RuleRows::Posting(table.get(key).iter());
        }

        let mut merge = PostingMerge::default();
        let mut rows = 0;
        for &key in supers {
            let bucket = table.get(key);
            if bucket.is_empty() {
                continue;
            }
            if merge.len == MERGE_BUCKETS {
                return scan;
            }
            merge.buckets[merge.len] = bucket;
            merge.len += 1;
            rows += bucket.len();
        }
        match merge.len {
            0 => RuleRows::Posting([].iter()),
            1 => RuleRows::Posting(merge.buckets[0].iter()),
            _ if rows > len / 2 => scan,
            _ => RuleRows::Merge(merge),
        }
    }
}

/// A switch, set per thread, that answers every lookup with the scan, so that a run
/// on one thread can compare the dispatch with the original loops.
#[cfg(test)]
pub(in crate::classify) mod scan_only {
    use std::cell::Cell;
    std::thread_local! {
        static ON: Cell<bool> = const { Cell::new(false) };
    }

    pub(in crate::classify) fn set(on: bool) {
        ON.with(|c| c.set(on));
    }

    pub(in crate::classify) fn get() -> bool {
        ON.with(Cell::get)
    }
}

#[derive(Default)]
pub(in crate::classify) struct PostingMerge<'a> {
    buckets: [&'a [u32]; MERGE_BUCKETS],
    len: usize,
}

pub(in crate::classify) enum RuleRows<'a> {
    Scan,
    Posting(std::slice::Iter<'a, u32>),
    Merge(PostingMerge<'a>),
}

impl RuleRows<'_> {
    /// Use the original slice traversal on a scan, including the small-table
    /// and low-memory paths.
    #[inline]
    pub(in crate::classify) fn all_rows<T>(
        self,
        table: &[T],
        mut visit: impl FnMut(usize, &T) -> bool,
    ) -> bool {
        match self {
            Self::Scan => table.iter().enumerate().all(|(row, rule)| visit(row, rule)),
            Self::Posting(mut rows) => rows.all(|&row| visit(row as usize, &table[row as usize])),
            Self::Merge(mut merge) => std::iter::from_fn(|| merge.next_row())
                .all(|row| visit(row as usize, &table[row as usize])),
        }
    }

    /// The candidates of either lookup in ascending row order. A row in both comes
    /// twice in a row, so a caller that needs each row once skips a repeat. Too many
    /// buckets in all fall back to the scan.
    pub(in crate::classify) fn union(self, other: Self) -> Self {
        let mut merge = PostingMerge::default();
        for rows in [self, other] {
            let buckets = match rows {
                Self::Scan => return Self::Scan,
                Self::Posting(rows) => {
                    let mut one = PostingMerge::default();
                    one.buckets[0] = rows.as_slice();
                    one.len = usize::from(!one.buckets[0].is_empty());
                    one
                }
                Self::Merge(merge) => merge,
            };
            for &bucket in &buckets.buckets[..buckets.len] {
                if merge.len == MERGE_BUCKETS {
                    return Self::Scan;
                }
                merge.buckets[merge.len] = bucket;
                merge.len += 1;
            }
        }
        Self::Merge(merge)
    }

    #[cfg(test)]
    pub(in crate::classify) fn indexed(&self) -> bool {
        !matches!(self, Self::Scan)
    }
}

impl PostingMerge<'_> {
    fn next_row(&mut self) -> Option<u32> {
        let (bucket, &row) = self.buckets[..self.len]
            .iter()
            .enumerate()
            .filter_map(|(bucket, rows)| rows.first().map(|row| (bucket, row)))
            .min_by_key(|&(_, row)| row)?;
        self.buckets[bucket] = &self.buckets[bucket][1..];
        if self.buckets[bucket].is_empty() {
            self.len -= 1;
            self.buckets[bucket] = self.buckets[self.len];
        }
        Some(row)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::Limits;
    use crate::classify::index::{Ex, NO_ROLE};
    use std::sync::atomic::{AtomicUsize, Ordering};

    const REAL: Role = 32;

    fn hierarchy(seed: u32) -> Index {
        let mut sup: Vec<Vec<Role>> = (0..REAL).map(|r| vec![r]).collect();
        // 0 -> 2, 4 -> 6 form a diamond. 6 and 8 are equivalent.
        for (r, s) in [(0, 2), (0, 4), (2, 6), (4, 6), (6, 8), (8, 6)] {
            sup[r].push(s);
            sup[r ^ 1].push(s ^ 1);
        }
        sup[6].push(28);
        sup[7].push(28);
        for r in (10..26).step_by(2) {
            let s = 10 + (r * 7 + seed * 11) % 8 * 2;
            sup[r as usize].push(s);
            sup[(r ^ 1) as usize].push(s ^ 1);
        }
        for r in 0..REAL as usize {
            let mut cursor = 0;
            while cursor < sup[r].len() {
                let s = sup[r][cursor] as usize;
                for i in 0..sup[s].len() {
                    let t = sup[s][i];
                    if !sup[r].contains(&t) {
                        sup[r].push(t);
                    }
                }
                cursor += 1;
            }
            sup[r].sort_unstable();
            sup[r].dedup();
        }
        let mut inv: Vec<_> = (0..REAL).map(|r| r ^ 1).collect();
        inv[28] = 28;
        inv[29] = NO_ROLE;
        let mut ix = Index::default();
        ix.roles = Roles {
            sup,
            inv,
            ..Roles::default()
        };
        ix
    }

    fn counting(seed: u32, rows: u32) -> DlIx {
        DlIx {
            base: REAL,
            counting: true,
            atmosts: (0..rows)
                .map(|k| (k % 7, 1, (k * 13 + seed) % (REAL + 13)))
                .collect(),
            lazy: (0..rows)
                .map(|k| {
                    (
                        (k % 2 == 0).then_some(k % 7),
                        1,
                        (k * 19 + seed) % (REAL + 13),
                        Box::new([]) as Box<[Ex]>,
                    )
                })
                .collect(),
            quals: (0..rows).map(|k| ((k * 17 + seed) % REAL, k)).collect(),
            ..DlIx::default()
        }
    }

    fn matching<T>(
        rows: RuleRows<'_>,
        table: &[T],
        eligible: impl Fn(usize) -> bool,
    ) -> Vec<usize> {
        let mut found = Vec::new();
        assert!(rows.all_rows(table, |row, _| {
            if eligible(row) {
                found.push(row);
            }
            true
        }));
        found
    }

    #[test]
    fn counting_buckets_match_the_ordered_scan() {
        for seed in 0..16 {
            let budget = numeric::Budget::new(&Limits::default(), 0, None);
            let ix = hierarchy(seed);
            let mut dx = counting(seed, 96);
            dx.build_counting_rules(&ix.roles, &budget).unwrap();
            assert!(dx.qualifiers_for_role(&ix, 0).indexed());
            assert!(dx.maxima_for_role(&ix, 6).indexed());
            for s in 0..REAL + 20 {
                let eligible = |row: usize| {
                    let (r, _) = dx.quals[row];
                    dx.inv(&ix, r).is_some_and(|r| dx.sub(&ix, s, r))
                };
                assert_eq!(
                    matching(dx.qualifiers_for_role(&ix, s), &dx.quals, eligible),
                    (0..dx.quals.len())
                        .filter(|&row| eligible(row))
                        .collect::<Vec<_>>(),
                );
                let eligible = |row: usize| dx.sub(&ix, s, dx.lazy[row].2);
                assert_eq!(
                    matching(dx.lazy_for_role(&ix, s), &dx.lazy, eligible),
                    (0..dx.lazy.len())
                        .filter(|&row| eligible(row))
                        .collect::<Vec<_>>(),
                );
                let eligible = |row: usize| dx.sub(&ix, s, dx.atmosts[row].2);
                assert_eq!(
                    matching(dx.maxima_for_role(&ix, s), &dx.atmosts, eligible),
                    (0..dx.atmosts.len())
                        .filter(|&row| eligible(row))
                        .collect::<Vec<_>>(),
                );
            }
        }
    }

    /// Candidates in ascending order, each once, as the rooted loops visit them.
    fn candidates<T>(rows: RuleRows<'_>, table: &[T]) -> Vec<usize> {
        let mut found: Vec<usize> = Vec::new();
        assert!(rows.all_rows(table, |row, _| {
            if found.last().is_none_or(|&last| last < row) {
                found.push(row);
            }
            true
        }));
        found
    }

    #[test]
    fn rooted_lookups_hold_every_row_that_the_original_tests_accept() {
        for seed in 0..16 {
            let budget = numeric::Budget::new(&Limits::default(), 0, None);
            let ix = hierarchy(seed);
            let mut dx = counting(seed, ROOTED_DISPATCH_ROWS as u32 + 32);
            dx.root = Some(314);
            assert!(dx.needs_counting_rules());
            dx.build_counting_rules(&ix.roles, &budget).unwrap();
            assert!(dx.rooted_qualifiers_for_role(&ix, 0).indexed());
            assert!(dx.rooted_maxima_for_role(&ix, 6).indexed());
            assert!(dx.maxima_for_guard(3).indexed());
            // Each lookup holds every accepted row. An indexed one holds no other row,
            // and a scan holds all of them.
            fn check(rows: RuleRows<'_>, len: usize, keep: &dyn Fn(usize) -> bool) {
                let indexed = rows.indexed();
                let got = candidates(rows, &vec![(); len]);
                let want: Vec<usize> = if indexed {
                    (0..len).filter(|&row| keep(row)).collect()
                } else {
                    (0..len).collect()
                };
                assert_eq!(got, want);
            }
            for s in 0..REAL + 20 {
                check(
                    dx.rooted_qualifiers_for_role(&ix, s),
                    dx.quals.len(),
                    &|row| dx.sub(&ix, s, dx.quals[row].0),
                );
                for t in [0, 1, 6, 9, 28, 29, REAL + 3, s ^ 1] {
                    let rows = dx
                        .rooted_maxima_for_role(&ix, s)
                        .union(dx.rooted_maxima_for_role(&ix, t));
                    check(rows, dx.atmosts.len(), &|row| {
                        let q = dx.atmosts[row].2;
                        dx.sub(&ix, s, q) || dx.sub(&ix, t, q)
                    });
                }
            }
            for guard in 0..10 {
                check(dx.maxima_for_guard(guard), dx.atmosts.len(), &|row| {
                    dx.atmosts[row].0 == guard
                });
            }
        }
    }

    #[test]
    fn rooted_tables_below_the_threshold_keep_the_scan_and_build_nothing() {
        let ix = hierarchy(0);
        let budget = numeric::Budget::new(&Limits::default(), 0, None);
        let below = ROOTED_DISPATCH_ROWS as u32 - 1;
        let mut short = counting(0, below);
        short.root = Some(314);
        // An unrooted run of the same size builds the ordinary tables.
        let mut unrooted = counting(0, below);
        assert!(unrooted.needs_counting_rules());
        unrooted.build_counting_rules(&ix.roles, &budget).unwrap();
        assert!(unrooted.maxima_for_role(&ix, 6).indexed());
        // The rooted run wants no tables, so the build site leaves them unbuilt, and
        // every rooted lookup scans.
        assert!(!short.needs_counting_rules());
        assert!(short.counting_rules.is_none());
        assert!(!short.rooted_dispatch(short.atmosts.len()));
        assert!(!short.rooted_qualifiers_for_role(&ix, 0).indexed());
        assert!(!short.rooted_maxima_for_role(&ix, 6).indexed());
        assert!(!short.maxima_for_guard(3).indexed());
        // At the threshold the same tables are built and read through the index.
        let mut long = counting(0, ROOTED_DISPATCH_ROWS as u32);
        long.root = Some(314);
        assert!(long.needs_counting_rules());
        long.build_counting_rules(&ix.roles, &budget).unwrap();
        assert!(long.rooted_dispatch(long.atmosts.len()));
        assert!(long.rooted_qualifiers_for_role(&ix, 0).indexed());
        assert!(long.rooted_maxima_for_role(&ix, 6).indexed());
        assert!(long.maxima_for_guard(3).indexed());
        // A long maximum table beside a short qualifier table indexes only the
        // maxima, and keeps no rooted qualifier postings.
        let mut mixed = counting(0, ROOTED_DISPATCH_ROWS as u32);
        mixed.quals.truncate(below as usize);
        mixed.root = Some(314);
        mixed.build_counting_rules(&ix.roles, &budget).unwrap();
        assert!(mixed.maxima_for_guard(3).indexed());
        assert!(!mixed.rooted_qualifiers_for_role(&ix, 0).indexed());
        let rules = mixed.counting_rules.as_ref().unwrap();
        assert_eq!(rules.rooted_qualifiers.logical_bytes(), 0);
        assert!(rules.guards.logical_bytes() > 0);
    }

    #[test]
    fn small_dense_and_unadmitted_counting_tables_use_the_scan() {
        let ix = hierarchy(0);
        let budget = numeric::Budget::new(&Limits::default(), 0, None);
        let small = counting(0, SMALL_TABLE as u32);
        assert!(!small.needs_counting_rules());
        assert!(!small.maxima_for_role(&ix, 0).indexed());
        let mut rooted = counting(0, ROOTED_DISPATCH_ROWS as u32 + 32);
        rooted.root = Some(314);
        assert!(rooted.needs_counting_rules());
        assert!(!rooted.maxima_for_guard(0).indexed());
        let mut small = counting(0, SMALL_TABLE as u32);
        small.root = Some(314);
        small.build_counting_rules(&ix.roles, &budget).unwrap();
        assert!(!small.maxima_for_guard(0).indexed());
        assert!(!small.rooted_qualifiers_for_role(&ix, 0).indexed());
        let mut unrooted = counting(0, ROOTED_DISPATCH_ROWS as u32 + 32);
        unrooted.build_counting_rules(&ix.roles, &budget).unwrap();
        assert!(!unrooted.maxima_for_guard(0).indexed());
        assert!(!unrooted.rooted_qualifiers_for_role(&ix, 0).indexed());
        let mut dense = counting(0, 96);
        for (row, (_, _, r)) in dense.atmosts.iter_mut().enumerate() {
            *r = if row % 2 == 0 { 2 } else { 4 };
        }
        dense.build_counting_rules(&ix.roles, &budget).unwrap();
        assert!(!dense.maxima_for_role(&ix, 0).indexed());
        assert!(dense.maxima_for_role(&ix, 2).indexed());
        let mut limited = counting(0, 96);
        let before = limited.bytes_poll(&mut |_| Ok::<(), Error>(())).unwrap();
        let limits = Limits {
            max_memory: Some(1),
            ..Limits::default()
        };
        let denied = numeric::Budget::new(&limits, 0, None);
        limited.build_counting_rules(&ix.roles, &denied).unwrap();
        assert!(limited.counting_rules.is_none());
        assert_eq!(denied.peak(), 0);
        assert!(!limited.maxima_for_role(&ix, 0).indexed());
        rooted.build_counting_rules(&ix.roles, &denied).unwrap();
        assert!(rooted.counting_rules.is_none());
        assert!(!rooted.maxima_for_guard(0).indexed());
        assert!(!rooted.rooted_qualifiers_for_role(&ix, 0).indexed());
        let unrooted_bytes = unrooted.counting_rules.as_ref().unwrap().bytes();
        rooted.build_counting_rules(&ix.roles, &budget).unwrap();
        assert!(rooted.counting_rules.as_ref().unwrap().bytes() > unrooted_bytes);
        limited.build_counting_rules(&ix.roles, &budget).unwrap();
        let added = limited.bytes_poll(&mut |_| Ok::<(), Error>(())).unwrap() - before;
        assert_eq!(added, limited.counting_rules.as_ref().unwrap().bytes());
        assert!(added > 0);
    }

    #[test]
    fn counting_dispatch_build_polls_during_a_table_and_drops_it_on_stop() {
        let ix = hierarchy(0);
        let checks = Arc::new(AtomicUsize::new(0));
        let checks_for_cancel = checks.clone();
        let limits = Limits {
            cancelled: Some(Arc::new(move || {
                checks_for_cancel.fetch_add(1, Ordering::Relaxed) > 0
            })),
            ..Limits::default()
        };
        let budget = numeric::Budget::new(&limits, 0, None);
        let mut dx = counting(0, 3 * POLL_CHANGED as u32);
        assert_eq!(
            dx.build_counting_rules(&ix.roles, &budget),
            Err(Error::Cancelled),
        );
        assert_eq!(checks.load(Ordering::Relaxed), 2);
        assert!(budget.peak() > 0);
        assert_eq!(budget.retained_storage(), (0, 0));
        assert!(dx.counting_rules.is_none());
    }
}
