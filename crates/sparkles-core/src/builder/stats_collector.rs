//! One permutation collector for the bulk builder and streaming compaction.
//! Both charge the replacement buffer before releasing the old allocation.

use super::correlations::RestTally;
use super::{
    CharSet, MAX_CHARSETS, MAX_CHARSETS_SEEN, PredicateStat, Stats, class_item, correlations,
    memory,
};
use crate::error::Error;
use crate::id::Id;
use crate::index::{Key, Perm};
use rustc_hash::FxHashMap;
use std::cmp::Reverse;

/// Compaction distinguishes a heuristic fallback from a binding refusal.
/// The builder has only a binding parent grant.
pub(crate) trait StatsCredit {
    type Failure;
    fn try_admit(&mut self, bytes: u64) -> Result<(), Self::Failure>;
    fn release_some(&mut self, bytes: u64);
}

impl StatsCredit for sparkles_budget::MemoryLease {
    type Failure = Error;
    fn try_admit(&mut self, bytes: u64) -> Result<(), Error> {
        self.try_grow(bytes).map_err(memory::refused)
    }
    fn release_some(&mut self, bytes: u64) {
        self.shrink(bytes)
            .expect("releasing charged collector storage");
    }
}

/// Incremental arrays and both signature maps share the builder's
/// collector allowance through serialization, respecting any explicit
/// [`super::BuildOptions::memory_budget`].
pub(crate) fn incremental_pool_for(
    opts: &super::BuildOptions,
) -> Result<sparkles_budget::ParentHandle, Error> {
    let plan = memory::BuildPlan::new(&mut opts.clone())?;
    Ok(memory::pool(plan.share(512)))
}

/// The parent of every working set of a partitioned partial compaction: the whole build
/// budget, or no limit without one.
pub(crate) fn partial_pool_for(opts: &super::BuildOptions) -> sparkles_budget::ParentHandle {
    memory::pool(opts.memory_budget.map_or(usize::MAX, |bytes| {
        usize::try_from(bytes).unwrap_or(usize::MAX)
    }))
}

/// Pre-admit `Vec<T>` growth (both old and new buffers live during reallocation) before
/// reserving capacity.
pub(crate) fn admit_vec_grow<T, C: StatsCredit>(
    vec: &mut Vec<T>,
    cap_bytes: &mut u64,
    admitted: &mut C,
    add: usize,
) -> std::result::Result<(), C::Failure> {
    let old_cap = vec.capacity();
    let len = vec.len();
    if len.saturating_add(add) <= old_cap {
        return Ok(());
    }
    let elem = std::mem::size_of::<T>();
    let next_cap = sparkles_budget::sizes::vec_grown(old_cap, len, add, elem);
    let next_bytes = (next_cap as u64).saturating_mul(elem as u64);
    admitted.try_admit(next_bytes)?;
    vec.reserve(add);
    let old_bytes = *cap_bytes;
    *cap_bytes = next_bytes;
    admitted.release_some(old_bytes);
    Ok(())
}

#[inline]
pub(crate) fn round_pow2(n: u64) -> u64 {
    if n == 0 {
        0
    } else {
        n.checked_next_power_of_two().unwrap_or(u64::MAX)
    }
}

// Three quarters of the 512 MiB collector share at full scale. The other
// quarter covers the other permutations, subject scratch and the remainder.
const CHARSET_MIB: usize = 384;

/// Collecting the map into the ranked vector starts with at least four
/// slots for a nonempty iterator. Charge the same capacity at admission.
fn ranked_bytes(len: usize) -> u64 {
    let slot = size_of::<CharSet>();
    (sparkles_budget::sizes::vec_grown(0, 0, len, slot) * slot) as u64
}

/// Collects planner statistics while a permutation is streamed in sorted order,
/// charging growth to the caller before allocating.
pub(crate) struct StatsCollector<C> {
    perm: Perm,
    rdf_type: Option<u64>,
    prev: Option<Key>,
    distinct0: u64,
    runs: bool,
    run_count: u64,
    run_distinct1: u64,
    out: Vec<(u64, u64, u64)>,
    out_cap_bytes: u64,
    classes: Vec<(u64, u64)>,
    classes_cap_bytes: u64,
    class_cur: Option<(u64, u64, u64)>,
    cs_cur: Vec<(u64, u64)>,
    cs_cur_cap_bytes: u64,
    cs_classes: Vec<(u64, u64)>,
    cs_classes_cap_bytes: u64,
    cs_preds: Vec<u64>,
    cs_preds_cap_bytes: u64,
    cs_counts: Vec<u64>,
    cs_counts_cap_bytes: u64,
    charsets: FxHashMap<Box<[u64]>, (u64, Vec<u64>)>,
    charsets_table_bytes: u64,
    // Fixed before the writers start. Using the live pool balance here
    // would make the selected signatures depend on thread scheduling.
    charset_bytes_left: u64,
    charset_bytes_exhausted: bool,
    cs_others: u64,
    cs_rest: RestTally,
    cs_rest_table_bytes: u64,
    pub(crate) patterns: Option<crate::patterns::PatternCollector>,
    pat_set_len: [usize; 2],
    pat_set_cap: [usize; 2],
    pat_last_p: [Option<u64>; 2],
    admitted: C,
}

impl<C: StatsCredit> StatsCollector<C> {
    pub(crate) fn new(perm: Perm, rdf_type: Option<u64>, admitted: C) -> Self {
        Self {
            perm,
            rdf_type,
            prev: None,
            distinct0: 0,
            runs: matches!(perm, Perm::Pso | Perm::Pos | Perm::Gspo),
            run_count: 0,
            run_distinct1: 0,
            out: Vec::new(),
            out_cap_bytes: 0,
            classes: Vec::new(),
            classes_cap_bytes: 0,
            class_cur: None,
            cs_cur: Vec::new(),
            cs_cur_cap_bytes: 0,
            cs_classes: Vec::new(),
            cs_classes_cap_bytes: 0,
            cs_preds: Vec::new(),
            cs_preds_cap_bytes: 0,
            cs_counts: Vec::new(),
            cs_counts_cap_bytes: 0,
            charsets: FxHashMap::default(),
            charsets_table_bytes: 0,
            charset_bytes_left: (CHARSET_MIB * memory::MIB) as u64,
            charset_bytes_exhausted: false,
            cs_others: 0,
            cs_rest: Default::default(),
            cs_rest_table_bytes: 0,
            patterns: None,
            pat_set_len: [0, 0],
            pat_set_cap: [0, 0],
            pat_last_p: [None, None],
            admitted,
        }
    }

    pub(super) fn limit_charsets(&mut self, plan: memory::BuildPlan) {
        self.charset_bytes_left = plan.share(CHARSET_MIB) as u64;
    }

    /// A node signature contains the entire subject signature and may
    /// also include incoming predicates. When the subject pass exhausted
    /// its byte allowance, rank just the output count by sketch in the node
    /// pass, which keeps several copies of the wider signatures.
    pub(crate) fn node_set_limit(&self, requested: usize) -> usize {
        if self.charset_bytes_exhausted {
            requested.min(correlations::MAX_NODE_SETS)
        } else {
            requested
        }
    }

    /// Keep a prefix of distinct signatures in SPO order. Once an item
    /// goes to the remainder it must never be admitted on a later visit.
    fn admit_charset(&mut self) -> std::result::Result<bool, C::Failure> {
        if self.charsets.len() == MAX_CHARSETS_SEEN || self.charset_bytes_exhausted {
            return Ok(false);
        }
        let payload = (self.cs_preds.len() as u64).saturating_mul(16);
        let old_cap = self.charsets.capacity();
        let grow = self.charsets.len() == old_cap;
        let table = if grow {
            let cap = sparkles_budget::sizes::table_grown(old_cap, self.charsets.len(), 1);
            sparkles_budget::sizes::table_bytes_for::<(Box<[u64]>, (u64, Vec<u64>))>(cap) as u64
        } else {
            self.charsets_table_bytes
        };
        // A replacement overlaps the old table. At finalization keep_top
        // builds the ranked vector while consuming the current table.
        let ranked = ranked_bytes(self.charsets.len() + 1);
        let overlap = if grow {
            ranked.max(self.charsets_table_bytes)
        } else {
            ranked
        };
        if payload.saturating_add(table).saturating_add(overlap) > self.charset_bytes_left {
            self.charset_bytes_exhausted = true;
            return Ok(false);
        }
        self.admitted.try_admit(payload)?;
        self.charset_bytes_left -= payload;
        if grow {
            self.admitted.try_admit(table)?;
            self.charsets.reserve(1);
            self.admitted.release_some(self.charsets_table_bytes);
            self.charsets_table_bytes = table;
        }
        Ok(true)
    }

    fn charset_done(&mut self) -> std::result::Result<(), C::Failure> {
        if self.cs_cur.is_empty() {
            return Ok(());
        }
        if !self.cs_classes.is_empty() {
            admit_vec_grow(
                &mut self.cs_cur,
                &mut self.cs_cur_cap_bytes,
                &mut self.admitted,
                self.cs_classes.len(),
            )?;
            self.cs_cur.append(&mut self.cs_classes);
        }
        self.cs_preds.clear();
        admit_vec_grow(
            &mut self.cs_preds,
            &mut self.cs_preds_cap_bytes,
            &mut self.admitted,
            self.cs_cur.len(),
        )?;
        self.cs_preds.extend(self.cs_cur.iter().map(|&(p, _)| p));
        if let Some((n, t)) = self.charsets.get_mut(&self.cs_preds[..]) {
            *n += 1;
            for (x, &(_, c)) in t.iter_mut().zip(&self.cs_cur) {
                *x += c;
            }
        } else if self.admit_charset()? {
            self.charsets.insert(
                self.cs_preds.clone().into_boxed_slice(),
                (1, self.cs_cur.iter().map(|&(_, c)| c).collect()),
            );
        } else {
            self.cs_others += 1;
            self.cs_counts.clear();
            admit_vec_grow(
                &mut self.cs_counts,
                &mut self.cs_counts_cap_bytes,
                &mut self.admitted,
                self.cs_cur.len(),
            )?;
            self.cs_counts.extend(self.cs_cur.iter().map(|&(_, c)| c));
            let new_items = self
                .cs_preds
                .iter()
                .filter(|p| !self.cs_rest.items.contains_key(*p))
                .count();
            let old_cap = self.cs_rest.items.capacity();
            if self.cs_rest.items.len().saturating_add(new_items) > old_cap {
                let next_cap = sparkles_budget::sizes::table_grown(
                    old_cap,
                    self.cs_rest.items.len(),
                    new_items,
                );
                let next_table_bytes =
                    sparkles_budget::sizes::table_bytes_for::<(u64, (i64, i64))>(next_cap) as u64;
                self.admitted.try_admit(next_table_bytes)?;
                self.cs_rest.items.reserve(new_items);
                let old_table_bytes = self.cs_rest_table_bytes;
                self.cs_rest_table_bytes = next_table_bytes;
                self.admitted.release_some(old_table_bytes);
            }
            self.cs_rest.add(1, &self.cs_preds, &self.cs_counts, 1);
        }
        self.cs_cur.clear();
        Ok(())
    }

    #[inline]
    pub(crate) fn push(&mut self, k: &Key) -> std::result::Result<(), C::Failure> {
        let new0 = self.prev.is_none_or(|p| p[0] != k[0]);
        if new0 {
            if let Some(p) = self.prev
                && self.runs
            {
                admit_vec_grow(
                    &mut self.out,
                    &mut self.out_cap_bytes,
                    &mut self.admitted,
                    1,
                )?;
                self.out.push((p[0], self.run_count, self.run_distinct1));
            }
            self.distinct0 += 1;
            self.run_count = 0;
            self.run_distinct1 = 0;
        }
        if new0 || self.prev.is_some_and(|p| p[1] != k[1]) {
            self.run_distinct1 += 1;
        }
        self.run_count += 1;
        if self.perm == Perm::Spo {
            if let Some(p) = &mut self.patterns {
                if new0 && !p.is_skipped() {
                    // Finish the previous subject first so if `pattern_bytes` trips `give_up`,
                    // we skip admitting even an unallocated scope's initial 32-byte growth.
                    p.subject_done();
                    self.pat_set_len = [0, 0];
                    self.pat_last_p = [None, None];
                }
                if !p.is_skipped() {
                    let t = usize::from(k[3] != Id::DEFAULT_GRAPH.0);
                    let will_push = self.pat_last_p[t] != Some(k[1]);
                    let old_cap = self.pat_set_cap[t];
                    let len = self.pat_set_len[t];
                    let mut grew: Option<(usize, u64)> = None;
                    if will_push && len == old_cap {
                        let next_cap = sparkles_budget::sizes::vec_grown(old_cap, len, 1, 8);
                        let next_bytes = (next_cap as u64).saturating_mul(8);
                        self.admitted.try_admit(next_bytes)?;
                        grew = Some((next_cap, (old_cap as u64).saturating_mul(8)));
                    }
                    p.push(k);
                    if let Some((next_cap, old_bytes)) = grew {
                        self.pat_set_cap[t] = next_cap;
                        self.admitted.release_some(old_bytes);
                    }
                    if will_push {
                        self.pat_set_len[t] += 1;
                        self.pat_last_p[t] = Some(k[1]);
                    }
                }
            }
            if new0 {
                self.charset_done()?;
            }
            match self.cs_cur.last_mut() {
                Some((p, c)) if *p == k[1] => *c += 1,
                _ => {
                    admit_vec_grow(
                        &mut self.cs_cur,
                        &mut self.cs_cur_cap_bytes,
                        &mut self.admitted,
                        1,
                    )?;
                    self.cs_cur.push((k[1], 1));
                }
            }
            if Some(k[1]) == self.rdf_type
                && let Some(item) = class_item(k[2])
            {
                match self.cs_classes.last_mut() {
                    Some((x, c)) if *x == item => *c += 1,
                    _ => {
                        admit_vec_grow(
                            &mut self.cs_classes,
                            &mut self.cs_classes_cap_bytes,
                            &mut self.admitted,
                            1,
                        )?;
                        self.cs_classes.push((item, 1));
                    }
                }
            }
        }
        if self.perm == Perm::Pos && Some(k[0]) == self.rdf_type {
            match &mut self.class_cur {
                Some((c, n, last)) if *c == k[1] => {
                    if *last != k[2] {
                        *n += 1;
                        *last = k[2];
                    }
                }
                cur => {
                    if let Some((c, n, _)) = cur.take() {
                        admit_vec_grow(
                            &mut self.classes,
                            &mut self.classes_cap_bytes,
                            &mut self.admitted,
                            1,
                        )?;
                        self.classes.push((c, n));
                    }
                    *cur = Some((k[1], 1, k[2]));
                }
            }
        }
        self.prev = Some(*k);
        Ok(())
    }

    pub(crate) fn flush(&mut self) -> std::result::Result<(), C::Failure> {
        if let Some(p) = self.prev.take()
            && self.runs
        {
            admit_vec_grow(
                &mut self.out,
                &mut self.out_cap_bytes,
                &mut self.admitted,
                1,
            )?;
            self.out.push((p[0], self.run_count, self.run_distinct1));
        }
        if let Some((c, n, _)) = self.class_cur.take() {
            admit_vec_grow(
                &mut self.classes,
                &mut self.classes_cap_bytes,
                &mut self.admitted,
                1,
            )?;
            self.classes.push((c, n));
        }
        self.charset_done()
    }

    /// POS has one run per predicate and one class count per distinct
    /// rdf:type object. Together they cover every possible SPO item.
    pub(crate) fn subject_item_bound(&self) -> Option<usize> {
        (self.perm == Perm::Pos).then(|| self.out.len().saturating_add(self.classes.len()))
    }

    /// Conservative `(transient_scratch, retained_delta)` allocated during [`Self::finish`].
    ///
    /// `transient_scratch` covers temporary buffers dropped when `finish` returns;
    /// `retained_delta` covers additional retained capacity kept inside `Stats` until
    /// serialization finishes (such as 32 B `PredicateStat` records vs 24 B tuples, unshrunk
    /// `keep_top` `Vec<CharSet>` capacity, and finalized `subject_rest` items).
    pub(crate) fn finalization_bytes(&self, subject_items: usize) -> (u64, u64) {
        match self.perm {
            Perm::Spo => {
                let charset_vec_bytes = ranked_bytes(self.charsets.len());
                // Evictions can only add items absent from the remainder.
                // When few sets are evicted, their widths can give a much
                // tighter bound than the full POS predicate and class count.
                let evict_new_items = if self.charsets.len() > MAX_CHARSETS {
                    let evict_count = self.charsets.len() - MAX_CHARSETS;
                    let mut sum_widths = 0usize;
                    let mut max_width = 0usize;
                    for preds in self.charsets.keys() {
                        sum_widths = sum_widths.saturating_add(preds.len());
                        max_width = max_width.max(preds.len());
                    }
                    subject_items
                        .saturating_sub(self.cs_rest.items.len())
                        .min(sum_widths)
                        .min(evict_count.saturating_mul(max_width))
                } else {
                    0
                };
                let old_rest_cap = self.cs_rest.items.capacity();
                let next_rest_cap = sparkles_budget::sizes::table_grown(
                    old_rest_cap,
                    self.cs_rest.items.len(),
                    evict_new_items,
                );
                let rest_map_grow = if next_rest_cap > old_rest_cap {
                    // Repeated inserts can grow through several intermediate
                    // tables. The last replacement overlaps its predecessor.
                    let table = sparkles_budget::sizes::table_bytes_for::<(u64, (i64, i64))>;
                    let previous = sparkles_budget::sizes::table_capacity(next_rest_cap / 2);
                    let overlap = if previous > old_rest_cap {
                        table(previous)
                    } else {
                        0
                    };
                    (table(next_rest_cap) + overlap) as u64
                } else {
                    0
                };
                let total_rest_items = (self.cs_rest.items.len() + evict_new_items) as u64;
                // `RestTally::finish` collects via `filter().collect()` (Vec doubling).
                let rest_vec_cap = match total_rest_items {
                    0 => 0,
                    n => round_pow2(n).max(4).saturating_mul(24),
                };
                // keep_top shrinks the ranked vector before finishing the
                // remainder. Its replacement can overlap the original.
                let shrink = if self.charsets.len() > MAX_CHARSETS {
                    (MAX_CHARSETS * size_of::<CharSet>()) as u64
                } else {
                    0
                };
                let transient = rest_map_grow.saturating_add(shrink.max(rest_vec_cap));
                let retained = charset_vec_bytes.saturating_add(rest_vec_cap);
                (transient, retained)
            }
            Perm::Pso => {
                let n = self.out.len() as u64;
                let in_bytes = n.saturating_mul(std::mem::size_of::<(u64, u64, u64)>() as u64);
                let out_bytes = n.saturating_mul(std::mem::size_of::<PredicateStat>() as u64);
                (in_bytes, out_bytes.saturating_sub(in_bytes))
            }
            Perm::Pos => {
                let map_bytes = if self.out.is_empty() {
                    0
                } else {
                    sparkles_budget::sizes::table_bytes_for::<(u64, u64)>(
                        sparkles_budget::sizes::table_capacity(self.out.len()),
                    ) as u64
                };
                (map_bytes, 0)
            }
            Perm::Gspo => ((self.out.len() as u64).saturating_mul(16), 0),
            _ => (0, 0),
        }
    }

    pub(crate) fn finish(
        mut self,
        stats: &mut Stats,
    ) -> (Option<crate::patterns::PatternCollector>, C) {
        match self.perm {
            Perm::Spo => {
                stats.distinct_subjects = self.distinct0;
                let mut rest = std::mem::take(&mut self.cs_rest);
                let sets = correlations::keep_top(
                    std::mem::take(&mut self.charsets),
                    MAX_CHARSETS,
                    &mut rest,
                );
                stats.charsets = sets.into();
                stats.charset_others = rest.n as u64;
                debug_assert!(rest.n as u64 >= self.cs_others);
                stats.correlations =
                    correlations::CorrelationSlot::Present(Box::new(correlations::Correlations {
                        version: correlations::VERSION,
                        subject_rest: rest.finish(),
                        ..Default::default()
                    }));
            }
            Perm::Osp => stats.distinct_objects = self.distinct0,
            Perm::Pso => {
                stats.distinct_predicates = self.distinct0;
                stats.predicates = self
                    .out
                    .iter()
                    .map(|&(p, count, ds)| PredicateStat {
                        p,
                        count,
                        distinct_subjects: ds,
                        distinct_objects: 0,
                    })
                    .collect();
            }
            Perm::Pos => {
                let m: FxHashMap<u64, u64> = self.out.iter().map(|&(p, _, d)| (p, d)).collect();
                for ps in &mut stats.predicates {
                    ps.distinct_objects = m.get(&ps.p).copied().unwrap_or(0);
                }
                self.classes
                    .sort_unstable_by_key(|&(class, n)| (Reverse(n), class));
                stats.classes = self.classes;
            }
            Perm::Gspo => {
                stats.graphs = self.out.iter().map(|&(g, n, _)| (g, n)).collect();
            }
            _ => {}
        }
        // The caller retains the credit with the finished statistics.
        (self.patterns.take(), self.admitted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_evicted_signature_needs_only_its_own_width_in_the_remainder() {
        const WIDTH: usize = 80;
        let predicates = (MAX_CHARSETS + 1) * WIDTH;
        let pool = memory::pool(512 * memory::MIB);
        // PSO and POS each retain a vector of 24-byte predicate runs.
        let _runs = pool
            .reserve(2 * 24 * predicates.next_power_of_two() as u64)
            .unwrap();
        let mut spo = StatsCollector::new(Perm::Spo, None, pool.reserve(0).unwrap());
        for p in 0..predicates {
            spo.push(&[
                (p / WIDTH) as u64,
                Id::new(crate::id::Tag::Vocab, p as u64).0,
                0,
                0,
            ])
            .unwrap();
        }
        spo.flush().unwrap();
        let (scratch, retained) = spo.finalization_bytes(predicates);
        let _hold = pool.reserve(scratch + retained).unwrap();
        let mut stats = Stats::default();
        let _credit = spo.finish(&mut stats);
        let rest = &stats.correlations.get().unwrap().subject_rest;
        assert_eq!((rest.n, rest.items.len()), (1, WIDTH));
    }

    #[test]
    fn small_ranked_vectors_charge_at_least_four_slots_when_nonempty() {
        let pool = memory::pool(4096);
        let mut spo = StatsCollector::new(Perm::Spo, None, pool.reserve(0).unwrap());
        assert_eq!(spo.finalization_bytes(0), (0, 0));
        for i in 1..=3 {
            spo.push(&[i, Id::new(crate::id::Tag::Vocab, i).0, 0, 0])
                .unwrap();
            spo.flush().unwrap();
            assert_eq!(
                spo.finalization_bytes(i as usize).1,
                4 * size_of::<CharSet>() as u64
            );
        }
    }

    #[test]
    fn subject_count_cap_alone_preserves_the_node_candidate_limit() {
        let pool = memory::pool(512 * memory::MIB);
        let mut spo = StatsCollector::new(Perm::Spo, None, pool.reserve(0).unwrap());
        for i in 0..=MAX_CHARSETS_SEEN as u64 {
            spo.push(&[i, Id::new(crate::id::Tag::Vocab, i).0, 0, 0])
                .unwrap();
        }
        spo.flush().unwrap();
        assert_eq!(spo.cs_others, 1);
        assert_eq!(spo.node_set_limit(100_000), 100_000);
    }

    #[test]
    fn wide_subject_signatures_fit_the_shared_permutation_pool() {
        const PREDICATES: u64 = 58_564;
        const SUBJECTS: u64 = 917_505;
        let plan = memory::BuildPlan::for_capacity(&mut Default::default(), None).unwrap();
        let limit = plan.share(512);
        let pool = memory::pool(limit);
        // PSO and POS each retain 65,536 run slots while SPO grows.
        let mut pso = StatsCollector::new(Perm::Pso, None, pool.reserve(0).unwrap());
        let mut pos = StatsCollector::new(Perm::Pos, None, pool.reserve(0).unwrap());
        for p in 0..PREDICATES {
            let k = [
                Id::new(crate::id::Tag::Vocab, p).0,
                0,
                0,
                Id::DEFAULT_GRAPH.0,
            ];
            pso.push(&k).unwrap();
            pos.push(&k).unwrap();
        }
        pso.flush().unwrap();
        pos.flush().unwrap();
        // Distinct signatures of mean width 29.6. At 7/8 of 2^20 buckets
        // the old collector needed 414.4 MiB of payload, 49 + 98 MiB of
        // overlapping tables and 3 MiB of predicate runs.
        let mut spo = StatsCollector::new(Perm::Spo, None, pool.reserve(0).unwrap());
        spo.limit_charsets(plan);
        let mut triples = 0;
        for s in 0..SUBJECTS {
            let suffix = PREDICATES - 44;
            let width = 27 + u64::from(s % 5 < 3);
            for p in (0..width).chain([28 + s / suffix, 44 + s % suffix]) {
                spo.push(&[
                    Id::new(crate::id::Tag::Vocab, s).0,
                    Id::new(crate::id::Tag::Vocab, p).0,
                    Id::new(crate::id::Tag::Vocab, 205_941_261).0,
                    Id::DEFAULT_GRAPH.0,
                ])
                .unwrap();
                triples += 1;
            }
        }
        spo.flush().unwrap();
        let mut stats = Stats::default();
        assert_eq!(
            spo.node_set_limit(correlations::MAX_NODE_SETS_SEEN),
            MAX_CHARSETS
        );
        assert_eq!(spo.node_set_limit(7), 7);
        let bound = pos.subject_item_bound().unwrap();
        let mut holds = Vec::new();
        for col in [spo, pso, pos] {
            let (scratch, retained) = col.finalization_bytes(bound);
            let _scratch = pool.reserve(scratch).unwrap();
            holds.push(pool.reserve(retained).unwrap());
            holds.push(col.finish(&mut stats).1);
        }
        assert_eq!(stats.distinct_predicates, PREDICATES);
        assert_eq!(stats.charsets.len(), MAX_CHARSETS);
        let rest = &stats.correlations.get().unwrap().subject_rest;
        assert_eq!(rest.n + MAX_CHARSETS as u64, SUBJECTS);
        assert_eq!(
            rest.item(Id::new(crate::id::Tag::Vocab, 0).0),
            Some((rest.n, rest.n))
        );
        let kept: u64 = stats.charsets.iter().flat_map(|c| &c.triples).sum();
        assert_eq!(kept + rest.items.iter().map(|i| i.2).sum::<u64>(), triples);
    }

    #[test]
    fn full_candidate_budget_still_counts_repeated_sets_and_classes() {
        let pool = memory::pool(4096);
        let t = Id::new(crate::id::Tag::Vocab, 1).0;
        let p = Id::new(crate::id::Tag::Vocab, 2).0;
        let c = Id::new(crate::id::Tag::Vocab, 3).0;
        let mut spo = StatsCollector::new(Perm::Spo, Some(t), pool.reserve(0).unwrap());
        spo.push(&[0, p, c, 0]).unwrap();
        spo.push(&[1, t, c, 0]).unwrap();
        assert_eq!(spo.node_set_limit(100_000), 100_000);
        // Just short of room for the class-bearing signature. A later
        // narrower set would fit but cannot reopen the candidate prefix.
        spo.charset_bytes_left = spo.charsets_table_bytes + ranked_bytes(2) + 16;
        spo.push(&[2, p, c, 0]).unwrap();
        spo.push(&[3, t, c, 0]).unwrap();
        spo.push(&[4, c, p, 0]).unwrap();
        spo.flush().unwrap();
        let mut stats = Stats::default();
        let (scratch, retained) = spo.finalization_bytes(4);
        let _hold = pool.reserve(scratch + retained).unwrap();
        let _credit = spo.finish(&mut stats);
        assert_eq!(stats.charsets.len(), 1);
        assert_eq!(stats.charsets[0].subjects, 2);
        let rest = &stats.correlations.get().unwrap().subject_rest;
        assert_eq!(rest.n, 3);
        assert_eq!(rest.item(t), Some((2, 2)));
        assert_eq!(rest.item(class_item(c).unwrap()), Some((2, 2)));
        assert_eq!(rest.item(c), Some((1, 1)));
    }

    #[test]
    fn exhausted_candidate_allowance_does_not_bypass_remainder_admission() {
        let pool = memory::pool(128);
        let mut spo = StatsCollector::new(Perm::Spo, None, pool.reserve(0).unwrap());
        spo.charset_bytes_left = 0;
        spo.push(&[0, Id::new(crate::id::Tag::Vocab, 1).0, 0, 0])
            .unwrap();
        assert!(matches!(spo.flush(), Err(Error::BudgetExceeded(_))));
        assert_eq!(spo.cs_rest.items.capacity(), 0);
        drop(spo);
        assert!(pool.reserve(128).is_ok());
    }

    #[test]
    fn class_ranking_breaks_ties_by_id() {
        let pool = memory::pool(1024);
        let mut col = StatsCollector::new(Perm::Pos, None, pool.reserve(0).unwrap());
        col.classes = vec![(9, 2), (3, 1), (4, 2), (8, 3)];
        let mut stats = Stats::default();
        let _credit = col.finish(&mut stats);
        assert_eq!(stats.classes, [(8, 3), (4, 2), (9, 2), (3, 1)]);
    }

    #[test]
    fn type_class_growth_is_admitted_before_allocation_and_released_on_failure() {
        let t = Id::new(crate::id::Tag::Vocab, 1).0;
        let pool = memory::pool(64);
        let mut col = StatsCollector::new(Perm::Spo, Some(t), pool.reserve(0).unwrap());
        let err = col
            .push(&[
                Id::new(crate::id::Tag::Vocab, 0).0,
                t,
                Id::new(crate::id::Tag::Vocab, 2).0,
                Id::DEFAULT_GRAPH.0,
            ])
            .unwrap_err();
        assert!(matches!(err, Error::BudgetExceeded(_)));
        assert_eq!(col.cs_cur.len(), 1);
        assert_eq!(col.cs_classes.capacity(), 0);
        drop(col);
        assert!(pool.reserve(64).is_ok());
    }
}
