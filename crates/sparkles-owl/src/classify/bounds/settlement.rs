//! Scratch ownership and pending queries shared by serial and parallel DL batches.

use super::*;

/// A failed module can be followed by another attempt on the same meter.
/// Only the rows returned to the caller survive the attempt.
pub(super) fn with_rows(
    meter: &Meter<'_>,
    run: impl FnOnce() -> Result<Option<Rows>, Error>,
) -> Result<Option<Rows>, Error> {
    let mark = meter.mark();
    let result = run();
    let kept = result
        .as_ref()
        .ok()
        .and_then(Option::as_ref)
        .map_or(0, Rows::bytes);
    meter.settle(mark, 0, kept);
    result
}

/// Moving axioms keeps their heaps live. Only the destination vector
/// needs new admission. The wave still owns the old vector and decisions.
pub(super) fn append_worker(
    dst: &mut Vec<K>,
    items: Vec<K>,
    outputs: &mut Held<'_>,
    s: &Scratch<'_>,
) -> Result<(), ScanStop> {
    for ax in items {
        s.scan_step()?;
        let bytes = dl_reduce::axiom_retained_heap_bytes(&ax);
        s.push(dst, ax)?;
        debug_assert!(outputs.bytes >= bytes);
        outputs.bytes = outputs.bytes.saturating_sub(bytes);
    }
    Ok(())
}

impl MeteredAxioms<'_> {
    pub(super) fn transfer_batch(
        mut self,
        dst: &mut Vec<K>,
        s: &Scratch<'_>,
    ) -> Result<(), ScanStop> {
        for k in self.axioms.drain(..) {
            s.scan_step()?;
            let bytes = dl_reduce::axiom_retained_heap_bytes(&k);
            s.push(dst, k)?;
            debug_assert!(self.heap >= bytes);
            self.heap = self.heap.saturating_sub(bytes);
        }
        Ok(())
    }
}

/// Index only proved roots. Check inheritance when a pending question needs
/// it, without materializing a descendant cross product for every target.
pub(super) struct Proofs<'a> {
    roots: FxHashMap<u32, FxHashSet<u32>>,
    held: Held<'a>,
}

impl<'a> Proofs<'a> {
    pub(super) fn new(s: &Scratch<'a>) -> Self {
        Self {
            roots: FxHashMap::default(),
            held: Held::new(s.meter),
        }
    }

    pub(super) fn insert(&mut self, sub: u32, sup: u32, s: &Scratch<'_>) -> Result<(), ScanStop> {
        s.scan_step()?;
        let roots = self.held.map_entry(&mut self.roots, sup, s)?;
        self.held.insert_set(roots, sub, s)?;
        Ok(())
    }

    pub(super) fn record(
        &mut self,
        axioms: &[K],
        low: &Taxonomy,
        s: &Scratch<'_>,
    ) -> Result<(), ScanStop> {
        for ax in axioms {
            s.scan_step()?;
            if let K::SubClassOf(C::Class(sub), C::Class(sup)) = ax
                && let (Some(sn), Some(dn)) = (low.node_of(sub), low.node_of(sup))
            {
                self.insert(sn as u32, dn as u32, s)?;
            }
        }
        Ok(())
    }

    pub(super) fn inherits(
        &self,
        x: u32,
        d: u32,
        rows: &Closure,
        s: &Scratch<'_>,
    ) -> Result<bool, ScanStop> {
        s.scan_step()?;
        let Some(roots) = self.roots.get(&d) else {
            return Ok(false);
        };
        if roots.contains(&x) || roots.contains(&rows.top) {
            return Ok(true);
        }
        let above = &rows.above[x as usize];
        if roots.len() < above.len() {
            s.scan_any(roots, |&p| Ok(rows.has(x, p)))
        } else {
            s.scan_any(above.iter(), |p| Ok(roots.contains(p)))
        }
    }

    pub(super) fn answers(
        &self,
        x: u32,
        d: u32,
        rows: &Closure,
        s: &Scratch<'_>,
    ) -> Result<bool, ScanStop> {
        if self.inherits(x, rows.bottom, rows, s)? || self.inherits(x, d, rows, s)? {
            return Ok(true);
        }
        // Overlay a small batch of certified edges on the full lower
        // saturation. Every new path alternates a (possibly empty) lower
        // path with a proved edge. Visit each reached target once, even
        // when a batch joins formerly distinct equivalence classes.
        // Larger batches keep the indexed one-hop check above. A miss
        // leaves the question open for exact settlement.
        const WIDTH: usize = 16;
        if self.roots.is_empty() || self.roots.len() > WIDTH {
            return Ok(false);
        }
        let mut queue = [x; WIDTH + 1];
        let mut end = 1;
        let mut next = 0;
        let mut seen = 0u16;
        let mut fuel = WIDTH * WIDTH;
        while next < end {
            let from = queue[next];
            next += 1;
            for (i, (&to, roots)) in self.roots.iter().enumerate() {
                s.scan_step()?;
                let bit = 1 << i;
                if seen & bit != 0 {
                    continue;
                }
                for &root in roots {
                    s.scan_step()?;
                    if fuel == 0 {
                        return Ok(false);
                    }
                    fuel -= 1;
                    if rows.has(from, root) {
                        if to == rows.bottom || rows.has(to, d) {
                            return Ok(true);
                        }
                        seen |= bit;
                        queue[end] = to;
                        end += 1;
                        break;
                    }
                }
            }
        }
        Ok(false)
    }
}

/// Each queue entry borrows a disjoint slice of the original, charged
/// worklist. A retry compacts or splits that slice without allocating.
pub(super) fn split<'a, T>(
    batch: &'a mut [T],
    queue: &mut Vec<&'a mut [T]>,
    s: &Scratch<'_>,
) -> Result<(), ScanStop> {
    let (left, right) = batch.split_at_mut(batch.len() / 2);
    s.push(queue, right)?;
    s.push(queue, left)?;
    Ok(())
}

pub(super) fn retain<T: Copy>(
    batch: &mut &mut [T],
    s: &Scratch<'_>,
    mut keep: impl FnMut(T) -> Result<bool, ScanStop>,
) -> Result<(), ScanStop> {
    let mut n = 0;
    for i in 0..batch.len() {
        s.scan_step()?;
        if keep(batch[i])? {
            batch[n] = batch[i];
            n += 1;
        }
    }
    *batch = &mut std::mem::take(batch)[..n];
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum Obl {
    Top(u32),
    Sub(u32, u32),
    Ind(usize, u32),
}

impl Obl {
    pub(super) fn key(self, rows: &Closure) -> (u8, usize, u32, usize) {
        match self {
            Self::Top(d) => (0, 0, d, 0),
            Self::Sub(x, d) => (1, rows.above[x as usize].len(), d, x as usize),
            Self::Ind(i, d) => (2, 0, d, i),
        }
    }

    // Obligation order makes (kind, depth, target) a contiguous range.
    // Test the target once before looking up any source in that range.
    pub(super) fn group_key(self, rows: &Closure) -> (u8, usize, u32) {
        let (kind, depth, target, _) = self.key(rows);
        (kind, depth, target)
    }

    pub(super) fn seeds<'a>(
        self,
        low: &'a Taxonomy,
        individuals: &[&'a NamedIndividual],
    ) -> impl Iterator<Item = &'a str> {
        let name = |x: u32| low.node(x as usize).classes.first().map(Class::as_str);
        match self {
            Self::Top(d) => [None, name(d)],
            Self::Sub(x, d) => [name(x), name(d)],
            Self::Ind(i, d) => [Some(individuals[i].as_str()), name(d)],
        }
        .into_iter()
        .flatten()
    }
}

/// Serial retries and parallel workers report the same evidence. A complete
/// answer settles the requested batch. A partial countermodel settles just
/// its own class pair, never a descendant, top query or individual type.
/// The decision vector is already admitted by the worker or batch.
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_evidence(
    obls: &[Obl],
    indices: &[usize],
    settled: &mut [bool],
    complete: bool,
    mut pairs: Vec<(u32, u32)>,
    proofs: &Proofs<'_>,
    rows: &Closure,
    s: &Scratch<'_>,
) -> Result<usize, ScanStop> {
    if !complete {
        sort_unique(&mut pairs, s)?;
    }
    let mut count = 0;
    for &i in indices {
        s.scan_step()?;
        if settled[i] {
            continue;
        }
        if complete
            || match obls[i] {
                Obl::Sub(x, d) => {
                    pairs.binary_search(&(x, d)).is_ok() || proofs.answers(x, d, rows, s)?
                }
                _ => false,
            }
        {
            settled[i] = true;
            count += 1;
        }
    }
    Ok(count)
}

pub(super) fn sort_unique<T: Ord + Copy>(v: &mut Vec<T>, s: &Scratch<'_>) -> Result<(), ScanStop> {
    dl_rules::sort_polled(v, &mut |_| s.scan_step())?;
    let mut n = 0;
    for i in 0..v.len() {
        s.scan_step()?;
        if n == 0 || v[n - 1] != v[i] {
            v[n] = v[i];
            n += 1;
        }
    }
    v.truncate(n);
    Ok(())
}

#[derive(Default)]
pub(super) struct Queries {
    pub(super) top: Vec<u32>,
    pub(super) classes: Vec<(u32, Vec<u32>)>,
    pub(super) individuals: Vec<(usize, Vec<u32>)>,
}

impl Queries {
    pub(super) fn group(
        obls: &[Obl],
        indices: &[usize],
        rows: &Closure,
        held: &mut Held<'_>,
        s: &Scratch<'_>,
    ) -> Result<Self, ScanStop> {
        let mut out = Self::default();
        let mut maps = Held::new(s.meter);
        let mut classes = FxHashMap::default();
        let mut individuals = FxHashMap::default();
        for &i in indices {
            s.scan_step()?;
            match obls[i] {
                Obl::Top(d) => held.push_vec(&mut out.top, d, s)?,
                Obl::Sub(x, d) => held.push_vec(maps.map_entry(&mut classes, x, s)?, d, s)?,
                Obl::Ind(x, d) => held.push_vec(maps.map_entry(&mut individuals, x, s)?, d, s)?,
            }
        }
        sort_unique(&mut out.top, s)?;
        held.reserve_vec(&mut out.classes, classes.len(), s)?;
        for (x, mut v) in classes {
            s.scan_step()?;
            sort_unique(&mut v, s)?;
            out.classes.push((x, v));
        }
        let rank = |x: u32| (rows.above[x as usize].len(), x);
        dl_rules::sort_polled_by(&mut out.classes, |a, b| rank(a.0) < rank(b.0), &mut |_| {
            s.scan_step()
        })?;
        held.reserve_vec(&mut out.individuals, individuals.len(), s)?;
        for (i, mut v) in individuals {
            s.scan_step()?;
            sort_unique(&mut v, s)?;
            out.individuals.push((i, v));
        }
        dl_rules::sort_polled_by(&mut out.individuals, |a, b| a.0 < b.0, &mut |_| {
            s.scan_step()
        })?;
        Ok(out)
    }

    pub(super) fn as_batch(&self) -> tableau::BatchQueries<'_> {
        tableau::BatchQueries {
            top_candidates: &self.top,
            class_pairs: &self.classes,
            ind_pairs: &self.individuals,
            unsat_nodes: &[],
            is_bottom_module: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{class, classify, ontology};
    use super::*;

    #[test]
    fn partial_evidence_distinguishes_proof_inheritance_from_model_refutation() {
        let input = ontology("SubClassOf(:X :Y) Declaration(Class(:Z))");
        let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let low = classify(&axioms, &Limits::default()).0.taxonomy;
        let id = |name: &str| low.node_of(&class(name)).unwrap() as u32;
        let (x, y, z) = (id("X"), id("Y"), id("Z"));
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &Limits::default(),
            work: Cell::new(0),
        };
        let rows = closure(&low, false, &s).unwrap().unwrap();
        let obls = [
            Obl::Sub(y, z),
            Obl::Sub(x, z),
            Obl::Top(z),
            Obl::Ind(y as usize, z),
        ];
        let mut proofs = Proofs::new(&s);
        let mut settled = [false; 4];
        let all = [0, 1, 2, 3];
        assert_eq!(
            apply_evidence(
                &obls,
                &all,
                &mut settled,
                false,
                vec![(y, z); 2],
                &proofs,
                &rows,
                &s
            )
            .unwrap(),
            1
        );
        assert_eq!(settled, [true, false, false, false]);
        proofs.insert(y, z, &s).unwrap();
        assert_eq!(
            apply_evidence(&obls, &all, &mut settled, false, vec![], &proofs, &rows, &s).unwrap(),
            1
        );
        assert_eq!(settled, [true, true, false, false]);
        assert_eq!(
            apply_evidence(&obls, &all, &mut settled, true, vec![], &proofs, &rows, &s).unwrap(),
            2
        );
        assert_eq!(settled, [true; 4]);
    }

    #[test]
    fn sibling_attempts_keep_only_the_returned_rows_under_an_exact_cap() {
        let limits = Limits::default();
        let sibling = 29;
        let cap = sibling + 2048;
        let accept = |n| n <= cap;
        let meter = Meter::new(Some(&accept));
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        s.grow(sibling).unwrap();
        for stop in [None, Some(Error::Cancelled), Some(Error::Timeout)] {
            let result = with_rows(&meter, || {
                s.grow(2048)?;
                match stop.clone() {
                    Some(e) => Err(e),
                    None => Ok(None),
                }
            });
            assert_eq!(
                result.map(|rows| rows.is_some()),
                stop.map_or(Ok(false), Err)
            );
            assert_eq!(meter.live(), sibling);
        }
        let result = with_rows(&meter, || {
            s.grow(2048)?;
            s.grow(1)?;
            unreachable!()
        });
        assert!(matches!(result, Err(Error::Memory { .. })));
        assert_eq!(meter.live(), sibling);
        let rows = with_rows(&meter, || {
            s.grow(128)?;
            let mut axioms = Vec::new();
            s.reserve(&mut axioms, 1)?;
            let axiom = K::SubClassOf(C::Class(class("A")), C::Class(class("B")));
            let bytes = dl_reduce::axiom_retained_heap_bytes(&axiom);
            s.grow(bytes)?;
            axioms.push(axiom);
            Ok(Some(Rows::proved(axioms, bytes)))
        })
        .unwrap()
        .unwrap();
        assert_eq!(meter.live(), sibling + rows.bytes());
        assert_eq!(meter.peak(), cap);
        s.grow(cap - meter.live()).unwrap();
        assert!(s.grow(1).is_err());
    }

    #[test]
    fn proof_overlay_follows_lower_paths_across_cycles_without_combining_incomparable_sources() {
        let input = ontology(
            "SubClassOf(:Leaf :A) SubClassOf(:B :C) SubClassOf(:D :E) Declaration(Class(:Other))",
        );
        let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let low = classify(&axioms, &Limits::default()).0.taxonomy;
        let id = |name: &str| low.node_of(&class(name)).unwrap() as u32;
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &Limits::default(),
            work: Cell::new(0),
        };
        let rows = closure(&low, false, &s).unwrap().unwrap();
        let mut proofs = Proofs::new(&s);
        for (x, y) in [("A", "B"), ("C", "A"), ("C", "D")] {
            proofs.insert(id(x), id(y), &s).unwrap();
        }
        let before = meter.live();
        assert!(proofs.answers(id("Leaf"), id("E"), &rows, &s).unwrap());
        assert!(!proofs.answers(id("Other"), id("E"), &rows, &s).unwrap());
        assert!(!proofs.answers(id("Leaf"), id("Other"), &rows, &s).unwrap());
        assert_eq!(meter.live(), before);
        proofs.insert(id("E"), rows.bottom, &s).unwrap();
        assert!(proofs.answers(id("Leaf"), id("Other"), &rows, &s).unwrap());
    }

    #[test]
    fn inherited_answers_follow_only_pending_pairs_and_poll_across_a_wide_row() {
        let body = (0..96)
            .map(|i| format!("SubClassOf(:Leaf :P{i}) SubClassOf(:Other :Q{i}) "))
            .collect::<String>();
        let input = ontology(&body);
        let axioms: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let low = classify(&axioms, &Limits::default()).0.taxonomy;
        let id = |name: &str| low.node_of(&class(name)).unwrap() as u32;
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &Limits::default(),
            work: Cell::new(0),
        };
        let rows = closure(&low, false, &s).unwrap().unwrap();
        let before = meter.live();
        let mut proofs = Proofs::new(&s);
        let leaf = id("Leaf");
        let target = id("Q0");
        for i in 0..96 {
            proofs.insert(id(&format!("Q{i}")), target, &s).unwrap();
        }
        let indexed = meter.live();
        assert!(indexed > before);
        let cancel = Limits {
            cancelled: Some(std::sync::Arc::new(|| true)),
            ..Limits::default()
        };
        let stopped = Scratch {
            limits: &cancel,
            work: Cell::new(0),
            ..s
        };
        assert!(matches!(
            proofs.answers(leaf, target, &rows, &stopped),
            Err(ScanStop::Caller(Error::Cancelled))
        ));
        assert_eq!(stopped.work.get(), 32);
        s.work.set(ROW_WORK - 8);
        assert!(matches!(
            proofs.answers(leaf, target, &rows, &s),
            Err(ScanStop::Over)
        ));
        s.work.set(0);
        assert!(!proofs.answers(leaf, target, &rows, &s).unwrap());
        assert!(proofs.answers(id("Other"), target, &rows, &s).unwrap());
        assert_eq!(meter.live(), indexed);
        proofs.insert(id("P1"), rows.bottom, &s).unwrap();
        assert!(proofs.answers(leaf, target, &rows, &s).unwrap());
        assert!(!proofs.answers(id("Other"), rows.bottom, &rows, &s).unwrap());
        drop(proofs);
        assert_eq!(meter.live(), before);
    }

    #[test]
    fn grouped_queries_release_partial_admissions_and_cancel_during_sorting() {
        let rows = Closure {
            above: super::super::Ancestors::new(65),
            top: 0,
            bottom: 1,
        };
        let obls: Vec<_> = (2..65)
            .rev()
            .flat_map(|d| [Obl::Ind(3, d), Obl::Top(d), Obl::Sub(2, d), Obl::Sub(2, d)])
            .collect();
        let indices: Vec<_> = (0..obls.len()).collect();
        let run = |limit, limits: &Limits| {
            let admit = |n| n <= limit;
            let meter = Meter::new(Some(&admit));
            let s = Scratch {
                meter: &meter,
                limits,
                work: Cell::new(0),
            };
            let result = {
                let mut held = Held::new(&meter);
                Queries::group(&obls, &indices, &rows, &mut held, &s).map(|group| {
                    let expected: Vec<_> = (2..65).collect();
                    assert_eq!(group.top, expected);
                    assert_eq!(group.classes, [(2, expected.clone())]);
                    assert_eq!(group.individuals, [(3, expected)]);
                    assert_eq!(held.bytes, meter.live());
                })
            };
            assert_eq!(meter.live(), 0);
            assert!(meter.peak() <= limit);
            (result, meter.peak(), s.work.get())
        };
        let (ok, peak, _) = run(usize::MAX, &Limits::default());
        ok.unwrap();
        run(peak, &Limits::default()).0.unwrap();
        assert!(matches!(
            run(peak - 1, &Limits::default()).0,
            Err(ScanStop::Caller(Error::Memory { .. }))
        ));
        let polls = AtomicUsize::new(0);
        let limits = Limits {
            cancelled: Some(std::sync::Arc::new(move || {
                polls.fetch_add(1, Ordering::Relaxed) >= 7
            })),
            ..Limits::default()
        };
        let (stop, _, work) = run(peak, &limits);
        assert!(matches!(stop, Err(ScanStop::Caller(Error::Cancelled))));
        assert_eq!(work, 256);
    }
}
