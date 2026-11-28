//! Dispatch counting premises in the order of the original rule tables.

use super::super::dl_clause::checked_hash_table_bytes;
use super::super::index::{Index, POLL_CHANGED, Role, Roles};
use super::super::{Error, numeric};
use super::DlIx;
use rustc_hash::FxHashMap;
use std::ops::Range;
use std::sync::Arc;

const SMALL_TABLE: usize = 4;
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

pub(super) struct CountingRules {
    maxima: Buckets,
    lazy: Buckets,
    qualifiers: Buckets,
}

impl CountingRules {
    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>() + self.maxima.bytes() + self.lazy.bytes() + self.qualifiers.bytes()
    }

    pub(super) fn logical_bytes(&self) -> usize {
        size_of::<Self>()
            + self.maxima.logical_bytes()
            + self.lazy.logical_bytes()
            + self.qualifiers.logical_bytes()
    }
}

impl DlIx {
    pub(in crate::classify) fn needs_counting_rules(&self) -> bool {
        self.counting
            && self.root.is_none()
            && [self.atmosts.len(), self.lazy.len(), self.quals.len()]
                .into_iter()
                .any(|len| len > SMALL_TABLE)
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
        let bound = [(nm, all_roles), (nl, all_roles), (nq, ordinary_roles)]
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
        let rules = Box::new(CountingRules {
            maxima,
            lazy,
            qualifiers,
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

#[derive(Default)]
pub(super) struct PostingMerge<'a> {
    buckets: [&'a [u32]; MERGE_BUCKETS],
    len: usize,
}

pub(super) enum RuleRows<'a> {
    Scan,
    Posting(std::slice::Iter<'a, u32>),
    Merge(PostingMerge<'a>),
}

impl RuleRows<'_> {
    /// Use the original slice traversal on a scan, including the small-table
    /// and low-memory paths.
    #[inline]
    pub(super) fn all_rows<T>(self, table: &[T], mut visit: impl FnMut(usize, &T) -> bool) -> bool {
        match self {
            Self::Scan => table.iter().enumerate().all(|(row, rule)| visit(row, rule)),
            Self::Posting(mut rows) => rows.all(|&row| visit(row as usize, &table[row as usize])),
            Self::Merge(mut merge) => std::iter::from_fn(|| merge.next_row())
                .all(|row| visit(row as usize, &table[row as usize])),
        }
    }

    #[cfg(test)]
    fn indexed(&self) -> bool {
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

    #[test]
    fn small_dense_and_unadmitted_counting_tables_use_the_scan() {
        let ix = hierarchy(0);
        let budget = numeric::Budget::new(&Limits::default(), 0, None);
        let small = counting(0, SMALL_TABLE as u32);
        assert!(!small.needs_counting_rules());
        assert!(!small.maxima_for_role(&ix, 0).indexed());
        let mut rooted = counting(0, 96);
        rooted.root = Some(314);
        assert!(!rooted.needs_counting_rules());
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
