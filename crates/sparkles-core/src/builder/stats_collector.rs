//! One permutation collector for the bulk builder and streaming compaction.
//! Both charge the replacement buffer before releasing the old allocation.

use super::correlations::RestTally;
use super::{
    MAX_CHARSETS, MAX_CHARSETS_SEEN, PredicateStat, Stats, class_item, correlations, memory,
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
/// collector allowance through serialization.
pub(crate) fn incremental_pool() -> Result<sparkles_budget::ParentHandle, Error> {
    let plan = memory::BuildPlan::new(&mut super::BuildOptions::default())?;
    Ok(memory::pool(plan.share(512)))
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
        let room = self.charsets.len() < MAX_CHARSETS_SEEN;
        match self.charsets.get_mut(&self.cs_preds[..]) {
            Some((n, t)) => {
                *n += 1;
                for (x, &(_, c)) in t.iter_mut().zip(&self.cs_cur) {
                    *x += c;
                }
            }
            None if room => {
                let entry_payload_bytes = (self.cs_preds.len() as u64).saturating_mul(16);
                self.admitted.try_admit(entry_payload_bytes)?;
                let old_cap = self.charsets.capacity();
                if self.charsets.len() == old_cap {
                    let next_cap =
                        sparkles_budget::sizes::table_grown(old_cap, self.charsets.len(), 1);
                    let next_table_bytes = sparkles_budget::sizes::table_bytes_for::<(
                        Box<[u64]>,
                        (u64, Vec<u64>),
                    )>(next_cap) as u64;
                    self.admitted.try_admit(next_table_bytes)?;
                    self.charsets.reserve(1);
                    let old_table_bytes = self.charsets_table_bytes;
                    self.charsets_table_bytes = next_table_bytes;
                    self.admitted.release_some(old_table_bytes);
                }
                self.charsets.insert(
                    self.cs_preds.clone().into_boxed_slice(),
                    (1, self.cs_cur.iter().map(|&(_, c)| c).collect()),
                );
            }
            None => {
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
                        sparkles_budget::sizes::table_bytes_for::<(u64, (i64, i64))>(next_cap)
                            as u64;
                    self.admitted.try_admit(next_table_bytes)?;
                    self.cs_rest.items.reserve(new_items);
                    let old_table_bytes = self.cs_rest_table_bytes;
                    self.cs_rest_table_bytes = next_table_bytes;
                    self.admitted.release_some(old_table_bytes);
                }
                self.cs_rest.add(1, &self.cs_preds, &self.cs_counts, 1);
            }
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

    /// Conservative `(transient_scratch, retained_delta)` allocated during [`Self::finish`].
    ///
    /// `transient_scratch` covers temporary buffers dropped when `finish` returns;
    /// `retained_delta` covers additional retained capacity kept inside `Stats` until
    /// serialization finishes (such as 32 B `PredicateStat` records vs 24 B tuples, unshrunk
    /// `keep_top` `Vec<CharSet>` capacity, and finalized `subject_rest` items).
    pub(crate) fn finalization_bytes(&self) -> (u64, u64) {
        match self.perm {
            Perm::Spo => {
                let charset_vec_bytes = (self.charsets.len() as u64)
                    .saturating_mul(std::mem::size_of::<crate::builder::CharSet>() as u64);
                // Zero-allocation upper bound on distinct items `keep_top` can evict into
                // `cs_rest`: bounded by both total widths and `evict_count * max_width`.
                let evict_new_items: usize = if self.charsets.len() > MAX_CHARSETS {
                    let evict_count = self.charsets.len() - MAX_CHARSETS;
                    let mut sum_widths = 0usize;
                    let mut max_width = 0usize;
                    for preds in self.charsets.keys() {
                        let w = preds.len();
                        sum_widths = sum_widths.saturating_add(w);
                        max_width = max_width.max(w);
                    }
                    sum_widths.min(evict_count.saturating_mul(max_width))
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
                    sparkles_budget::sizes::table_bytes_for::<(u64, (i64, i64))>(next_rest_cap)
                        as u64
                } else {
                    0
                };
                let total_rest_items = (self.cs_rest.items.len() + evict_new_items) as u64;
                // `RestTally::finish` collects via `filter().collect()` (Vec doubling).
                let rest_vec_cap = round_pow2(total_rest_items).saturating_mul(24);
                let transient = rest_map_grow.saturating_add(rest_vec_cap.saturating_mul(2));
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
                stats.charsets = sets;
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
        let t = Id::vocab(1).0;
        let pool = memory::pool(64);
        let mut col = StatsCollector::new(Perm::Spo, Some(t), pool.reserve(0).unwrap());
        let err = col
            .push(&[Id::vocab(0).0, t, Id::vocab(2).0, Id::DEFAULT_GRAPH.0])
            .unwrap_err();
        assert!(matches!(err, Error::BudgetExceeded(_)));
        assert_eq!(col.cs_cur.len(), 1);
        assert_eq!(col.cs_classes.capacity(), 0);
        drop(col);
        assert!(pool.reserve(64).is_ok());
    }
}
