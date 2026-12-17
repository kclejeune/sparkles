//! Exact subsumption scans within a single context. Summaries cover one long
//! last-head posting. A stale dead member can only weaken a block rejection.
use super::*;
use crate::classify::dl_rules::Meter;

const BLOCK: usize = 64;
const PROMOTE: usize = 4 * BLOCK;

#[derive(Clone, Copy)]
pub(super) struct Block {
    common: u64,
    union: u64,
    min_body: u8,
    min_head: u8,
    max_body: u8,
    max_head: u8,
}

impl Block {
    const EMPTY: Self = Self {
        common: !0,
        union: 0,
        min_body: u8::MAX,
        min_head: u8::MAX,
        max_body: 0,
        max_head: 0,
    };

    fn include(&mut self, e: Cand) {
        self.common &= e.sig;
        self.union |= e.sig;
        self.min_body = self.min_body.min(e.body_len);
        self.min_head = self.min_head.min(e.head_len);
        self.max_body = self.max_body.max(e.body_len);
        self.max_head = self.max_head.max(e.head_len);
    }

    pub(super) fn forward(&self, sig: u64, body: usize, head: usize) -> bool {
        self.common & !sig == 0
            && usize::from(self.min_body) <= body
            && usize::from(self.min_head) <= head
    }

    fn backward(&self, sig: u64, body: usize, head: usize) -> bool {
        // A maximum of 255 represents every length from 255 upwards.
        sig & !self.union == 0
            && usize::from(self.max_body) >= body.min(255)
            && usize::from(self.max_head) >= head.min(255)
    }
}

#[derive(Clone)]
pub(super) struct HotPosting {
    key: Lit,
    blocks: Vec<Block>,
}

impl HotPosting {
    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>() + self.blocks.capacity() * size_of::<Block>()
    }
}

impl Store {
    /// Runs one insertion with the meter of its scans ([`Scan`]).
    pub(super) fn insertion_scan<R>(&mut self, f: impl FnOnce(&mut Self, &mut Scan) -> R) -> R {
        f(self, &mut Scan::new())
    }

    pub(super) fn groups<'a, T>(
        &'a self,
        key: Option<Lit>,
        ids: &'a [T],
    ) -> impl DoubleEndedIterator<Item = (Option<&'a Block>, &'a [T])> {
        let hot = self.hot.as_deref().filter(|h| Some(h.key) == key);
        ids.chunks(if hot.is_some() { BLOCK } else { usize::MAX })
            .enumerate()
            .map(move |(i, group)| (hot.and_then(|h| h.blocks.get(i)), group))
    }
}

/// Summarize only complete immutable blocks. The unsummarized suffix is
/// always searched exactly, including after an optional growth is skipped.
#[derive(Default)]
enum Promotion {
    #[default]
    None,
    Start(Lit, [Block; PROMOTE / BLOCK]),
    Append(Block),
}

impl Promotion {
    fn prepare<S: Sink>(store: &Store, head: &[Lit], scan: &mut Scan, out: &mut S) -> Option<Self> {
        let Some(&key) = head.last() else {
            return Some(Self::None);
        };
        let Some(ids) = store
            .by_last
            .get(&key)
            .filter(|p| p.len() >= PROMOTE && p.len().is_multiple_of(BLOCK))
        else {
            return Some(Self::None);
        };
        if !out.dl().subsumption_blocks {
            return Some(Self::None);
        }
        let mut summarize = |members: &[Cand]| -> Option<Block> {
            let mut block = Block::EMPTY;
            for &e in members {
                if !scan.read(1, out) {
                    return None;
                }
                block.include(e);
            }
            Some(block)
        };
        if let Some(h) = &store.hot {
            if h.key != key {
                return Some(Self::None);
            }
            let first = h.blocks.len() * BLOCK;
            return Some(Self::Append(summarize(&ids[first..first + BLOCK])?));
        }
        let mut blocks = [Block::EMPTY; PROMOTE / BLOCK];
        for (block, members) in blocks.iter_mut().zip(ids.as_chunks::<BLOCK>().0) {
            *block = summarize(members)?;
        }
        Some(Self::Start(key, blocks))
    }

    /// The sink has already admitted the peak for the insertion. Reuse the
    /// released reallocation overlap only after the mandatory indexes are in
    /// place. Optional growth cannot cause a second, hard budget refusal.
    fn commit(self, store: &mut Store, spare: usize) -> usize {
        match self {
            Self::Start(key, blocks) if size_of::<HotPosting>() + size_of_val(&blocks) <= spare => {
                let hot = Box::new(HotPosting {
                    key,
                    blocks: Vec::from(blocks),
                });
                let bytes = hot.bytes();
                store.hot = Some(hot);
                bytes
            }
            Self::Append(block) => {
                let blocks = &mut store.hot.as_mut().unwrap().blocks;
                if vec_grow_bound(blocks).is_some_and(|n| n <= spare) {
                    vec_push_delta(blocks, block)
                } else {
                    0
                }
            }
            _ => 0,
        }
    }
}

/// The meter of one insertion's scans: the forward search for a clause that subsumes the
/// new one, the backward search for the clauses it retires, and the staging of its
/// postings. Every read counts toward the meter's cadence, so a long scan checks the
/// run's bounds every [`crate::classify::dl_rules::METER_CHECK`] reads and answers a
/// stop.
///
/// The scans charge nothing to the work bound. That bound counts the conclusions a run
/// derives, kept or redundant, and the rule that derived the clause has counted it. The
/// default bounds are sized from such counts. A charge for the reads of the insertions
/// as well raised the work of `ore_ont_5303` of the ORE 2015 DL set on one thread from
/// the 739,258 units that its rules charge to 1,309,894, and it put the counting run of
/// `ore_ont_1853`, whose rules charge 160,273, past its bound of 262,144. The search for
/// a stable subsumer that the rooted rules make before a derivation
/// ([`crate::classify::dl_rules::stably_subsumed_with`]) charges its reads, since it
/// stands in for a conclusion that the run then neither derives nor counts.
pub(super) struct Scan {
    meter: Meter,
}

impl Scan {
    pub(super) fn new() -> Self {
        Self {
            meter: Meter::checks(),
        }
    }

    /// Canonicalize the caller-owned literals in place. A short slice has a
    /// bounded library sort. The long path polls during sorting and compaction.
    pub(super) fn normalize<S: Sink>(&mut self, literals: &mut Vec<Lit>, out: &mut S) -> bool {
        if literals.len() <= 16 {
            literals.sort_unstable();
            literals.dedup();
            return true;
        }
        // A freshly assembled side may already be ordered, including when a rule
        // rebuilds just the other side of its conclusion.
        let mut repeats = false;
        let mut unordered = false;
        for pair in literals.windows(2) {
            if !self.read(1, out) {
                return false;
            }
            if pair[0] > pair[1] {
                unordered = true;
                break;
            }
            repeats |= pair[0] == pair[1];
        }
        if unordered {
            if crate::classify::dl_rules::sort_polled(literals, &mut |n| {
                self.read(n, out).then_some(()).ok_or(())
            })
            .is_err()
            {
                return false;
            }
        } else if !repeats {
            return true;
        }
        let mut unique = 0;
        for i in 0..literals.len() {
            if !self.read(1, out) {
                return false;
            }
            if unique == 0 || literals[i] != literals[unique - 1] {
                literals[unique] = literals[i];
                unique += 1;
            }
        }
        literals.truncate(unique);
        true
    }

    pub(super) fn signature<S: Sink>(
        &mut self,
        body: &[Lit],
        head: &[Lit],
        out: &mut S,
    ) -> Option<u64> {
        let mut sig = 0;
        for &l in body.iter().chain(head) {
            if !self.read(1, out) {
                return None;
            }
            sig |= l.sig_bit();
        }
        Some(sig)
    }

    /// Counts `n` reads of the insertion, false once a check of the run's bounds stopped
    /// the scan.
    #[inline]
    pub(super) fn read<S: Sink>(&mut self, n: usize, out: &mut S) -> bool {
        self.meter.read(n, out)
    }
}

#[derive(Clone, Copy)]
struct Retire {
    id: u32,
    x_succ_eq: bool,
    // Conditional contradictions may have been anchored under any body literal.
    anchor: Option<Lit>,
    slot: usize,
}

#[derive(Default)]
pub(super) struct RetirementPlan {
    matches: Vec<Retire>,
    promotion: Promotion,
}

impl RetirementPlan {
    pub(super) fn prepare<S: Sink>(
        store: &Store,
        body: &[Lit],
        head: &[Lit],
        sig: u64,
        scan: &mut Scan,
        out: &mut S,
    ) -> Option<Self> {
        let mut plan = Self {
            promotion: Promotion::prepare(store, head, scan, out)?,
            matches: Vec::new(),
        };
        let result = plan.find(store, body, head, sig, scan, out);
        if result.is_none() {
            plan.release(out);
            return None;
        }
        Some(plan)
    }

    fn find<S: Sink>(
        &mut self,
        store: &Store,
        body: &[Lit],
        head: &[Lit],
        sig: u64,
        scan: &mut Scan,
        out: &mut S,
    ) -> Option<()> {
        let mut pick = None;
        for &l in head {
            if !scan.read(1, out) {
                return None;
            }
            let Some(v) = store.by_lit.get(&l) else {
                return Some(());
            };
            let v = Store::published_ids(v, store.clauses.len());
            if v.is_empty() {
                return Some(());
            }
            if pick.is_none_or(|(_, p): (Lit, &[u32])| v.len() < p.len()) {
                pick = Some((l, v));
            }
        }
        let mut visit = |id: u32, scan: &mut Scan, out: &mut S| -> Option<()> {
            if !scan.read(1, out) {
                return None;
            }
            let s = &store.clauses[id as usize];
            if store.is_dead(id as usize) || sig & !s.sig != 0 {
                return Some(());
            }
            let mut step = |n| scan.read(n, out);
            if !subset_with(body, s.c.body(), &mut step)?
                || !subset_with(head, s.c.head(), &mut step)?
            {
                return Some(());
            }
            // A short batch updates the hint in constant time per match.
            let mut locate = |v: &[Cand]| -> Option<Option<usize>> {
                if !scan.read(1, out) {
                    return None;
                }
                let (mut lo, mut hi) = (0, v.len());
                while lo < hi {
                    if !scan.read(1, out) {
                        return None;
                    }
                    let mid = lo + (hi - lo) / 2;
                    match v[mid].id.cmp(&id) {
                        std::cmp::Ordering::Equal => return Some(Some(mid)),
                        std::cmp::Ordering::Less => lo = mid + 1,
                        std::cmp::Ordering::Greater => hi = mid,
                    }
                }
                Some(None)
            };
            let (anchor, slot) = if let Some(l) = s.c.head().last() {
                (None, locate(&store.by_last[l])?.expect("last-head posting"))
            } else if let Some(i) = locate(&store.empty)? {
                (None, i)
            } else {
                let mut found = None;
                for l in s.c.body() {
                    let bucket = store.by_anchor.get(l).map_or(&[][..], Vec::as_slice);
                    if let Some(slot) = locate(bucket)? {
                        found = Some((Some(*l), slot));
                        break;
                    }
                }
                found.expect("anchored contradiction")
            };
            let r = Retire {
                id,
                anchor,
                slot,
                x_succ_eq: s.x_succ_eq,
            };
            let matches = &mut self.matches;
            if matches.len() == matches.capacity() {
                let Some(bound) = vec_grow_bound(matches) else {
                    out.speculative_overflow();
                    return None;
                };
                if !out.admit_dl(bound) {
                    return None;
                }
                let delta = vec_push_delta(matches, r);
                out.commit_dl(bound, delta);
            } else {
                matches.push(r);
            }
            Some(())
        };
        if let Some((key, ids)) = pick {
            // by_last[key] is an insertion-ordered subsequence of by_lit[key].
            // Equal cardinalities prove that their blocks contain identical IDs.
            let same = store.hot.as_ref().is_some_and(|h| h.key == key)
                && store.by_last[&key].len() == ids.len();
            for (block, group) in store.groups(same.then_some(key), ids) {
                if let Some(b) = block {
                    if !scan.read(1, out) {
                        return None;
                    }
                    if !b.backward(sig, body.len(), head.len()) {
                        continue;
                    }
                }
                for &id in group {
                    visit(id, scan, out)?;
                }
            }
        } else if body.is_empty() {
            #[cfg(test)]
            anchor_probe::inserted_empty_head(0, store.clauses.len());
            for id in 0..store.clauses.len() {
                visit(id as u32, scan, out)?;
            }
        } else {
            // Every weaker clause contains every body literal. The shortest
            // posting is sufficient, but the signature and exact subset tests
            // above are still required. IDs remain in retirement order.
            let mut shortest: Option<&[u32]> = None;
            for l in body {
                if !scan.read(1, out) {
                    return None;
                }
                let ids = store.by_body.get(l).map_or(&[][..], Vec::as_slice);
                let ids = Store::published_ids(ids, store.clauses.len());
                if shortest.is_none_or(|old| ids.len() < old.len()) {
                    shortest = Some(ids);
                }
                if ids.is_empty() {
                    break;
                }
            }
            let ids = shortest.unwrap_or_default();
            #[cfg(test)]
            anchor_probe::inserted_empty_head(body.len(), ids.len());
            for &id in ids {
                visit(id, scan, out)?;
            }
        }
        Some(())
    }

    pub(super) fn release<S: Sink>(self, out: &mut S) {
        let bytes = self.matches.capacity() * size_of::<Retire>();
        drop(self);
        if bytes != 0 {
            out.credit_dl(bytes);
        }
    }

    /// Short batches fit between checkpoints. Larger batches build a private
    /// bitmap so refusal at any position drops one flat buffer.
    pub(super) fn retire<S: Sink>(&self, store: &mut Store, scan: &mut Scan, out: &mut S) -> bool {
        if self.matches.len() <= BLOCK {
            if !self.matches.is_empty() && !scan.read(self.matches.len(), out) {
                return false;
            }
            for r in &self.matches {
                r.apply(store);
            }
            return true;
        }
        // Both the head posting and the all-clauses scan visit IDs in order.
        let last = self.matches.last().unwrap().id as usize;
        let words = store.retired.len().max(last / 64 + 1);
        let bytes = words * size_of::<u64>();
        if !out.admit_dl(bytes) {
            return false;
        }
        let mut retired = Vec::with_capacity(words);
        let mut eqs = 0;
        let ready = (|| {
            for i in 0..words {
                if !scan.read(1, out) {
                    return false;
                }
                retired.push(store.retired.get(i).copied().unwrap_or(0));
            }
            for r in &self.matches {
                if !scan.read(1, out) {
                    return false;
                }
                let id = r.id as usize;
                retired[id / 64] |= 1 << (id % 64);
                eqs += usize::from(r.x_succ_eq);
            }
            true
        })();
        if !ready {
            drop(retired);
            out.commit_dl(bytes, 0);
            return false;
        }
        let old = store.retired.capacity() * size_of::<u64>();
        store.retired = retired;
        store.owned_bytes = store.owned_bytes - old + bytes;
        if let Some(terms) = &mut store.terms {
            terms.x_succ_eqs -= eqs;
        }
        out.commit_dl(bytes, bytes);
        if old != 0 {
            out.credit_dl(old);
        }
        true
    }

    pub(super) fn publish(&mut self, store: &mut Store, spare: usize) -> usize {
        std::mem::take(&mut self.promotion).commit(store, spare)
    }
}

impl Retire {
    fn apply(self, store: &mut Store) {
        #[cfg(test)]
        crate::classify::dl_rules::meter_probe::visit(1);
        let s = &mut store.clauses[self.id as usize];
        s.dead = true;
        retire_x_succ(s, store.terms.as_deref_mut());
        let bucket = if let Some(l) = s.c.head().last() {
            &mut store.by_last.get_mut(l).unwrap()[..]
        } else if let Some(l) = self.anchor {
            &mut store.by_anchor.get_mut(&l).unwrap()[..]
        } else {
            &mut store.empty[..]
        };
        debug_assert_eq!(bucket[self.slot].id, self.id);
        bucket[self.slot].dead = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::classify::dl_rules::{DlRun, METER_CHECK};
    use crate::classify::saturate::Concl;
    use std::cell::Cell;

    #[derive(Default)]
    struct Budget {
        run: DlRun,
        live: usize,
        grants: usize,
        refuse: Option<usize>,
        cadence: Cell<usize>,
        stop: bool,
        checks_left: Cell<Option<usize>>,
    }
    impl Sink for Budget {
        fn send(&mut self, _: Ex, _: Concl) {}
        fn me(&mut self, _: Concl) {}
        fn dl(&self) -> &DlRun {
            &self.run
        }
        fn meter_reads(&self) -> Option<&Cell<usize>> {
            Some(&self.cadence)
        }
        fn go_on(&self) -> bool {
            if let Some(n) = self.checks_left.get() {
                self.checks_left.set(Some(n.saturating_sub(1)));
                return n != 0;
            }
            !self.stop
        }
        fn admit_dl(&mut self, n: usize) -> bool {
            self.grants += 1;
            if Some(self.grants) == self.refuse {
                return false;
            }
            self.live += n;
            true
        }
        fn commit_dl(&mut self, n: usize, kept: usize) {
            self.live -= n.checked_sub(kept).unwrap();
        }
        fn credit_dl(&mut self, n: usize) {
            self.live -= n;
        }
    }

    fn build(n: usize, enabled: bool) -> (Store, Budget) {
        let mut budget = Budget::default();
        budget.run.subsumption_blocks = enabled;
        let mut store = Store::default();
        for i in 0..n as u32 {
            assert!(store.add_parts_admitted(
                vec![Lit::x(i)],
                vec![Lit::x(9000), Lit::x(9001)],
                &mut budget
            ));
        }
        assert_eq!(store.bytes(), store.scan_bytes());
        assert_eq!(store.bytes(), budget.live);
        (store, budget)
    }

    /// An insertion's scans check the run's bounds at the meter's cadence and charge the
    /// work bound nothing, whatever they read: the bound counts conclusions, and the rule
    /// that derived the clause has counted it. With a charge for the reads, the counting
    /// run of `ore_ont_1853` passed its bound of 262,144 where its rules charge 160,273.
    #[test]
    fn insertion_scans_check_the_bounds_and_charge_no_work() {
        use crate::classify::dl_rules::{SUBSUME_WORK_READS, meter_probe};
        // every clause shares its last head literal, and the plain posting has no block
        // summaries, so the forward search of one more reads them all
        let n = 4 * METER_CHECK;
        assert!(n > 8 * SUBSUME_WORK_READS);
        meter_probe::take();
        let (mut store, mut budget) = build(n, false);
        let (reads, checks, most) = meter_probe::take();
        assert!(reads >= n * (n - 1) / 2, "{reads} reads of {n} insertions");
        assert!(
            checks >= reads / METER_CHECK,
            "{checks} checks of {reads} reads"
        );
        assert!(most <= METER_CHECK, "{most} reads between two checks");
        assert_eq!(budget.run.work(), 0);
        assert_eq!(budget.run.guard_work(), 0);
        // one more insertion with a new body: the forward and the backward search both
        // read the whole posting, and a stop at the first check ends them
        let one = |store: &mut Store, budget: &mut Budget| {
            store.add_parts_admitted(
                vec![Lit::x(n as u32)],
                vec![Lit::x(9000), Lit::x(9001)],
                budget,
            )
        };
        budget.checks_left.set(Some(0));
        assert!(!one(&mut store, &mut budget));
        assert!(store.interrupted);
        assert_eq!(store.clauses.len(), n);
        assert_eq!(budget.run.work(), 0);
        store.interrupted = false;
        budget.checks_left.set(None);
        meter_probe::take();
        assert!(one(&mut store, &mut budget));
        let (reads, checks, _) = meter_probe::take();
        assert!(
            reads >= 2 * n && checks >= 2,
            "{reads} reads, {checks} checks"
        );
        assert_eq!(store.clauses.len(), n + 1);
        assert_eq!(budget.run.work(), 0);
        assert_eq!(store.bytes(), budget.live);
    }

    #[test]
    fn block_scans_match_exact_reads_for_disjunctions_and_retired_members() {
        let (mut indexed, mut budget) = build(PROMOTE + 2, true);
        let (plain, _) = build(PROMOTE + 2, false);
        let key = Lit::x(9001);
        let query = Clause::new(vec![], vec![Lit::x(9000), key]);
        let lookup = |s: &Store| {
            let mut reads = 0;
            let result = s.subsumed_with(query.body(), query.head(), query.sig(), &mut |n| {
                reads += n;
                true
            });
            assert_eq!(
                result,
                Some(s.subsumed_by_every(query.body(), query.head()))
            );
            reads
        };
        assert!(plain.hot.is_none());
        let slow = lookup(&plain);
        let fast = lookup(&indexed);
        eprintln!(
            "{} disjunctive candidates, forward lookup reads {slow} -> {fast}",
            PROMOTE + 2
        );
        assert!(fast * 8 < slow);
        assert_eq!(lookup(&indexed.clone()), fast);
        // All posting members have one body literal. A longer new body
        // cannot retire any member, including when every signature bit collides.
        let backward_reads = |s: &Store| {
            use crate::classify::dl_rules::meter_probe;
            let mut scan = Scan::new();
            let mut out = Budget::default();
            meter_probe::take();
            let plan =
                RetirementPlan::prepare(s, &[Lit::x(2), Lit::x(3)], &[key], 0, &mut scan, &mut out)
                    .unwrap();
            assert!(plan.matches.is_empty());
            plan.release(&mut out);
            meter_probe::take().0
        };
        let back_slow = backward_reads(&plain);
        let back_fast = backward_reads(&indexed);
        eprintln!("backward lookup reads {back_slow} -> {back_fast}");
        assert!(back_fast * 8 < back_slow);
        assert!(indexed.add_admitted(query.clone(), &mut budget));
        assert_eq!(
            (0..indexed.clauses.len())
                .filter(|&i| !indexed.is_dead(i))
                .count(),
            1
        );
        assert_eq!(indexed.bytes(), budget.live);
        assert!(indexed.add_parts_admitted_with_fact(
            vec![],
            query.head().to_vec(),
            false,
            true,
            None,
            &mut budget
        ));
        assert!(indexed.clauses.last().unwrap().from_root);
        indexed.check_cands();
        assert!(indexed.add_parts_admitted_with_fact(
            vec![],
            vec![key],
            true,
            true,
            Some(17),
            &mut budget
        ));
        assert!(indexed.holds_unit(key, true));
        assert_eq!(indexed.clauses.last().unwrap().sent, Some(17));
        assert_eq!(indexed.bytes(), indexed.scan_bytes());
    }

    #[test]
    fn saturated_lengths_and_fingerprint_collisions_require_exact_subsets() {
        let a = Lit::x(2);
        let b = (3..1000)
            .map(Lit::x)
            .find(|l| l.sig_bit() == a.sig_bit())
            .unwrap();
        let key = Lit::x(9999);
        let mut budget = Budget::default();
        budget.run.subsumption_blocks = true;
        let mut store = Store::default();
        for i in 0..=PROMOTE as u32 {
            let mut body: Vec<_> = (1000..1253 + (i % 4)).map(Lit::x).collect();
            body.push(Lit::x(2000 + i));
            assert!(store.add_parts_admitted(body, vec![a, key], &mut budget));
        }
        let wide = store.clauses[PROMOTE - 1].c.clone();
        assert_eq!(wide.body().len(), 257);
        for q in [
            wide.clone(),
            Clause::new(wide.body().to_vec(), vec![b, key]),
            Clause::new(vec![a], wide.body().to_vec()),
        ] {
            assert_eq!(
                store.subsumed_with(q.body(), q.head(), q.sig(), &mut |_| true),
                Some(store.subsumed_by_every(q.body(), q.head()))
            );
        }
        assert!(
            store
                .hot
                .as_ref()
                .unwrap()
                .blocks
                .iter()
                .all(|v| v.backward(0, 257, 2))
        );
        let mut proper = wide.body().to_vec();
        proper.remove(0);
        assert!(store.add_parts_admitted(proper, vec![a, key], &mut budget));
        assert!(store.is_dead(PROMOTE - 1));
        assert!(store.add_parts_admitted(vec![b], vec![], &mut budget));
        assert!(!store.is_dead(store.clauses.len() - 1));
        let query = Clause::new(vec![a], vec![key]);
        assert_eq!(
            store.subsumed_with(query.body(), query.head(), query.sig(), &mut |_| true),
            Some(false)
        );
    }

    #[test]
    fn retirement_refusal_preserves_live_clauses_and_releases_every_grant() {
        for refuse in [1, 2, 3, 4] {
            let (mut store, mut budget) = build(12, true);
            let before = store.bytes();
            budget.grants = 0;
            budget.refuse = Some(refuse);
            assert!(!store.add_admitted(Clause::new(vec![], vec![]), &mut budget));
            assert!(store.interrupted);
            assert_eq!(store.clauses.len(), 12);
            assert!((0..store.clauses.len()).all(|i| !store.is_dead(i)));
            assert_eq!(budget.live, before);
            assert_eq!(store.scan_bytes(), before);
            store.check_cands();
        }
        for count in [PROMOTE, PROMOTE + 1] {
            let (mut store, mut budget) = build(count, true);
            budget.refuse = Some(budget.grants + 1);
            let before = budget.live;
            assert!(!store.add_parts_admitted(
                vec![Lit::x(7000)],
                vec![Lit::x(9000), Lit::x(9001)],
                &mut budget
            ));
            assert_eq!(store.clauses.len(), count);
            assert_eq!(store.bytes(), before);
            assert_eq!(budget.live, before);
            assert_eq!(store.hot.is_some(), count > PROMOTE);
        }
    }

    #[test]
    fn optional_summaries_decline_growth_and_leave_an_exact_tail() {
        let (mut store, mut out) = build(PROMOTE, true);
        let key = Lit::x(9001);
        let start = Promotion::prepare(&store, &[key], &mut Scan::new(), &mut out).unwrap();
        assert!(matches!(start, Promotion::Start(..)));
        assert_eq!(start.commit(&mut store, 0), 0);
        assert!(store.hot.is_none());
        for i in PROMOTE..PROMOTE + BLOCK {
            assert!(store.add_parts_admitted(
                vec![Lit::x(i as u32)],
                vec![Lit::x(9000), key],
                &mut out
            ));
        }
        let grow = Promotion::prepare(&store, &[key], &mut Scan::new(), &mut out).unwrap();
        assert!(matches!(grow, Promotion::Append(_)));
        assert_eq!(grow.commit(&mut store, 0), 0);
        assert_eq!(store.hot.as_ref().unwrap().blocks.len(), PROMOTE / BLOCK);
        let tail = &store.clauses.last().unwrap().c;
        assert_eq!(
            store.subsumed_with(tail.body(), tail.head(), tail.sig(), &mut |_| true),
            Some(true)
        );
        assert_eq!(store.bytes(), out.live);
    }

    #[test]
    fn cancellation_before_a_short_commit_preserves_hints_and_equality_counts() {
        let (mut store, mut budget) = build(40, true);
        store.terms = Some(Box::default());
        // Simulate the processed equality marker counter as well as queued clauses.
        store.clauses[0].x_succ_eq = true;
        store.terms.as_mut().unwrap().x_succ_eqs = 1;
        let before = budget.live;
        let mut scan = Scan::new();
        let plan = RetirementPlan::prepare(&store, &[], &[], 0, &mut scan, &mut budget).unwrap();
        let mut scan = Scan::new();
        budget.cadence.set(METER_CHECK - 5);
        budget.stop = true;
        assert!(!plan.retire(&mut store, &mut scan, &mut budget));
        plan.release(&mut budget);
        assert_eq!(budget.live, before);
        assert!((0..store.clauses.len()).all(|i| !store.is_dead(i)));
        assert!(store.clauses[0].x_succ_eq);
        assert_eq!(store.terms.as_ref().unwrap().x_succ_eqs, 1);
        store.check_cands();
        budget.stop = false;
        assert!(store.add_parts_admitted(vec![], vec![], &mut budget));
        assert_eq!(
            (0..store.clauses.len())
                .filter(|&i| !store.is_dead(i))
                .count(),
            1
        );
        assert_eq!(store.terms.as_ref().unwrap().x_succ_eqs, 0);
    }

    #[test]
    fn refusing_a_large_retirement_drops_the_staged_bitmap_without_undoing_clauses() {
        use crate::classify::dl_rules::meter_probe;
        let mut store = Store::default();
        let mut out = Budget::default();
        for i in 0..4096 {
            assert!(store.add_admitted(Clause::new(vec![], vec![Lit::x(i)]), &mut out));
        }
        store.clauses[0].x_succ_eq = true;
        store.terms = Some(Box::default());
        store.terms.as_mut().unwrap().x_succ_eqs = 1;
        let plan =
            RetirementPlan::prepare(&store, &[], &[], 0, &mut Scan::new(), &mut out).unwrap();
        let before = out.live;
        out.cadence.set(0);
        // the third check of the bounds, after 3,072 of the 4,160 reads, stops the batch
        out.checks_left.set(Some(2));
        meter_probe::take();
        meter_probe::take_gap();
        assert!(!plan.retire(&mut store, &mut Scan::new(), &mut out));
        let reads = meter_probe::take().0;
        assert!((2048..4096).contains(&reads), "{reads} reads");
        assert_eq!(
            meter_probe::take_gap(),
            0,
            "a staged batch wrote a live clause"
        );
        assert_eq!(out.live, before);
        assert_eq!(store.terms.as_ref().unwrap().x_succ_eqs, 1);
        assert!((0..4096).all(|i| !store.is_dead(i)));
        store.check_cands();
        out.checks_left.set(None);
        assert!(plan.retire(&mut store, &mut Scan::new(), &mut out));
        assert!((0..4096).all(|i| store.is_dead(i)));
        assert_eq!(store.terms.as_ref().unwrap().x_succ_eqs, 0);
        plan.release(&mut out);
    }

    #[test]
    fn wide_index_preflight_and_postings_stop_before_publication() {
        let mut store = Store::default();
        let mut out = Budget::default();
        let shared = 7;
        let head = (100..4196)
            .map(|i| {
                let Made::Lit(l) = Lit::eq(Term::Fun(shared), Term::Fun(i)) else {
                    unreachable!()
                };
                l
            })
            .collect();
        let c = Clause::new(vec![], head);
        out.stop = true;
        assert!(
            store
                .index_preflight(&[], c.head(), &mut Scan::new(), &mut out)
                .is_none()
        );
        out.stop = false;
        let (anchor, bound) = store
            .index_preflight(&[], c.head(), &mut Scan::new(), &mut out)
            .unwrap();
        let bound = bound + size_of_val(&*c.lits);
        assert!(out.admit_dl(bound));
        // the third check of the bounds stops the staging of the 4,096 postings
        out.checks_left.set(Some(2));
        let sig = c.sig();
        assert!(!store.stage_and_publish(
            c,
            sig,
            (false, false, None),
            &mut RetirementPlan::default(),
            anchor,
            bound,
            &mut Scan::new(),
            &mut out
        ));
        let (partial, n) = store.staged_postings.as_ref().unwrap();
        assert!((1024..4096).contains(n));
        let first = partial.head()[0];
        assert!(store.equality_ids(shared).is_empty());
        assert!(Store::published_ids(&store.by_lit[&first], store.clauses.len()).is_empty());
        store.kill_head(first);
        assert!(store.clauses.is_empty() && store.by_last.is_empty() && store.queue.is_empty());
        assert_eq!(out.live, store.scan_bytes());

        out.cadence.set(METER_CHECK - 2);
        let retry = Clause::new(vec![], vec![Lit::x(99)]);
        assert!(!store.add_admitted(retry.clone(), &mut out));
        assert!(store.equality_ids(shared).is_empty());
        out.checks_left.set(None);
        assert!(store.add_admitted(retry, &mut out));
        assert!(store.equality_ids(shared).is_empty());
        assert!(store.by_lit[&first].is_empty());
        assert_eq!(store.by_lit[&Lit::x(99)], [0]);
        assert_eq!(out.live, store.scan_bytes());
    }

    #[test]
    fn stopped_body_postings_are_invisible_and_unwound_before_id_reuse() {
        let mut store = Store::default();
        let mut out = Budget::default();
        let head = Lit::x(9);
        let first = Lit::x(100);
        let c = Clause::new((100..4196).map(Lit::x).collect(), vec![head]);
        let (anchor, bound) = store
            .index_preflight(c.body(), c.head(), &mut Scan::new(), &mut out)
            .unwrap();
        let bound = bound + size_of_val(&*c.lits);
        assert!(out.admit_dl(bound));
        out.cadence.set(0);
        out.checks_left.set(Some(2));
        let sig = c.sig();
        assert!(!store.stage_and_publish(
            c,
            sig,
            (false, false, None),
            &mut RetirementPlan::default(),
            anchor,
            bound,
            &mut Scan::new(),
            &mut out
        ));
        assert!(store.clauses.is_empty());
        assert!((1024..4096).contains(&store.staged_postings.as_ref().unwrap().1));
        assert_eq!(store.by_body[&first], [0]);
        assert!(Store::published_ids(&store.by_body[&first], 0).is_empty());
        assert_eq!(out.live, store.scan_bytes());

        out.cadence.set(METER_CHECK - 2);
        let retry = Clause::new(vec![Lit::x(50)], vec![Lit::x(51)]);
        assert!(!store.add_admitted(retry.clone(), &mut out));
        assert_eq!(out.live, store.scan_bytes());
        out.checks_left.set(None);
        assert!(store.add_admitted(retry, &mut out));
        assert!(store.staged_postings.is_none());
        assert!(store.by_lit[&head].is_empty());
        assert!(store.by_body[&first].is_empty());
        assert_eq!(store.by_body[&Lit::x(50)], [0]);
        assert_eq!(out.live, store.scan_bytes());
    }

    #[test]
    fn canonical_parts_enter_the_store_without_a_second_sort() {
        use crate::classify::dl_rules::meter_probe;
        let mut head: Vec<_> = (0..4096).map(Lit::x).collect();
        let mut store = Store::default();
        let mut out = Budget::default();
        meter_probe::take();
        assert!(Scan::new().normalize(&mut head, &mut out));
        assert_eq!(meter_probe::take().0, head.len() - 1);
        assert!(
            store
                .add_sorted_parts_admitted(Vec::new(), head, 0, (false, false, None), &mut out)
                .0
        );
        let reads = meter_probe::take().0;
        assert!(reads < 8 * 4096, "{reads} reads for canonical input");
    }

    #[test]
    fn a_last_head_summary_never_hides_a_nonterminal_head_occurrence() {
        let (mut store, mut budget) = build(PROMOTE + 1, true);
        let key = Lit::x(9001);
        let guard = Lit::x(4000);
        let marker = Clause::new(vec![guard], vec![key, Lit::x(10000)]);
        assert!(store.add_admitted(marker, &mut budget));
        let victim = store.clauses.len() - 1;
        let strong = Clause::new(vec![guard], vec![key]);
        assert!(store.add_admitted(strong, &mut budget));
        assert!(store.is_dead(victim));
        assert!((0..victim).all(|i| !store.is_dead(i)));
        store.check_cands();
    }

    #[test]
    fn conditional_backward_search_uses_the_rarest_body_and_preserves_polarity() {
        let mut store = Store::default();
        let mut budget = Budget::default();
        for i in 0..2048 {
            assert!(store.add_parts_admitted(
                vec![Lit::x(1), Lit::x(i + 10)],
                vec![Lit::x(5000 + i)],
                &mut budget,
            ));
        }
        assert!(store.add_parts_admitted(vec![Lit::x(10)], vec![Lit::x(1)], &mut budget));
        assert!(store.add_parts_admitted(
            vec![Lit::x(1), Lit::x(10), Lit::x(3)],
            vec![],
            &mut budget
        ));
        let before = store.clone();
        let (ok, seen) = anchor_probe::observe(true, || {
            store.add_parts_admitted(vec![Lit::x(1), Lit::x(10)], vec![], &mut budget)
        });
        assert!(ok);
        assert_eq!(seen.back, 3);
        for (id, old) in before.clauses.iter().enumerate() {
            let expected = old.c.body().contains(&Lit::x(1)) && old.c.body().contains(&Lit::x(10));
            assert_eq!(store.is_dead(id), expected);
        }
        assert_eq!(store.scan_bytes(), budget.live);
        eprintln!(
            "conditional backward candidates {} -> {}, retained {} bytes",
            before.clauses.len(),
            seen.back,
            budget.live
        );
    }

    #[test]
    fn cancelling_a_backward_scan_after_a_match_leaves_the_store_untouched() {
        let (mut store, mut budget) = build(150, true);
        let before = store.bytes();
        budget.cadence.set(METER_CHECK - 22);
        budget.stop = true;
        assert!(!store.add_parts_admitted(vec![], vec![], &mut budget));
        assert!(store.interrupted);
        assert_eq!(store.clauses.len(), 150);
        assert!((0..store.clauses.len()).all(|i| !store.is_dead(i)));
        assert_eq!(budget.live, before);
        store.check_cands();
        budget.stop = false;
        store.interrupted = false;
        assert!(store.add_parts_admitted(vec![], vec![], &mut budget));
        assert_eq!(
            (0..store.clauses.len())
                .filter(|&i| !store.is_dead(i))
                .count(),
            1
        );
        assert_eq!(budget.live, store.scan_bytes());
    }

    #[test]
    fn kept_classification_rederives_weaker_disjunction_after_removing_unit() {
        use crate::classify::{Classifier, Expansion, Limits};
        use crate::ofn_read::parse;
        // Whichever of the 14 alternatives sorts last, 286 different heads
        // contain it. If A sorts last, all 364 heads share that posting.
        let mut base = String::from(
            "Prefix(:=<urn:subsumption:>) Ontology(\nSubClassOf(:Start ObjectIntersectionOf(\n",
        );
        for a in 0..14 {
            for b in a + 1..14 {
                for c in b + 1..14 {
                    base.push_str("ObjectUnionOf(:A");
                    for i in 0..14 {
                        if ![a, b, c].contains(&i) {
                            base.push_str(&format!(" :X{i}"));
                        }
                    }
                    base.push_str(")\n");
                }
            }
        }
        base.push_str(concat!(
            "))\nSubClassOf(:Start ObjectUnionOf(:A :B))\n",
            "SubClassOf(:B :Goal)\nSubClassOf(:A :Goal)\nClassAssertion(:Start :i)\n)"
        ));
        let axioms = parse(&base).unwrap().axioms;
        let unit = parse("Prefix(:=<urn:subsumption:>) Ontology(SubClassOf(:Start :A))")
            .unwrap()
            .axioms;
        let mut expected = None;
        for (threads, expansion) in [1, 4]
            .into_iter()
            .flat_map(|n| [Expansion::Cautious, Expansion::Eager].map(|strategy| (n, strategy)))
        {
            let limits = Limits {
                threads,
                expansion,
                ..Default::default()
            };
            let mut kept = Classifier::of(&axioms);
            let original = kept.classify(&limits).unwrap();
            assert!(
                kept.sat.ctx.iter().filter_map(|c| c.get()).any(|ctx| {
                    let st = ctx.st.lock();
                    crate::classify::dl_rules::dl(&st).is_some_and(|d| d.store.hot.is_some())
                }),
                "no promoted posting with {threads} threads and {expansion:?}"
            );
            let goal = crate::model::Class::new("urn:subsumption:Goal");
            let start = crate::model::Class::new("urn:subsumption:Start");
            let a = crate::model::Class::new("urn:subsumption:A");
            assert!(original.taxonomy.is_subclass(&start, &goal));
            assert!(!original.taxonomy.is_subclass(&start, &a));
            let description = kept.describe(&goal);
            let realization = kept.realization();
            kept.add(&unit);
            let with = kept.classify(&limits).unwrap();
            assert!(with.taxonomy.is_subclass(&start, &a));
            let with_description = kept.describe(&goal);
            let with_realization = kept.realization();
            let mut all = axioms.clone();
            all.extend(unit.iter().cloned());
            assert_eq!(
                with.taxonomy,
                Classifier::of(&all).classify(&limits).unwrap().taxonomy
            );
            kept.remove(&unit);
            for refused in [
                Limits {
                    max_memory: Some(1),
                    ..limits.clone()
                },
                Limits {
                    charge: Some(std::sync::Arc::new(|_| false)),
                    ..limits.clone()
                },
            ] {
                assert!(kept.classify(&refused).is_err());
            }
            let again = kept.classify(&limits).unwrap();
            assert_eq!(kept.describe(&goal), description);
            assert_eq!(kept.realization(), realization);
            assert!(original.complete && with.complete && again.complete);
            assert_ne!(with.taxonomy, original.taxonomy);
            assert_eq!(again.taxonomy, original.taxonomy);
            let result = (
                original.taxonomy,
                with.taxonomy,
                description,
                realization,
                with_description,
                with_realization,
            );
            assert_eq!(&result, expected.get_or_insert_with(|| result.clone()));
        }
    }
}
