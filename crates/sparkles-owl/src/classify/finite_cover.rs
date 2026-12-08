//! Certify a Horn lower taxonomy by countermodels from finitely many Horn
//! strengthenings and, for the remaining pairs, one bottom-locality module.
use super::*;
use crate::transform::Meter;
use crate::vocab;
use AxiomKind as K;
use ClassExpression as C;
use std::cell::Cell;
use std::collections::BTreeSet;

// Bound optional search independently of input order, available memory and scheduling.
const MAX_CHOICES: usize = 32;
const MAX_PAIRS: usize = 4096;
// Stop comparing after the current source row even when the taxonomy is dense.
const MAX_COMPARE_STEPS: usize = 1 << 24;
type Cover<'a> = (&'a Class, &'a BTreeSet<C>);
const PLAN_BYTES: usize = MAX_CHOICES * (size_of::<Cover<'_>>() + 2 * size_of::<usize>());

fn cover(k: &K) -> Option<Cover<'_>> {
    let K::EquivalentClasses(cs) = k else {
        return None;
    };
    if cs.len() != 2 {
        return None;
    }
    match (cs.first()?, cs.last()?) {
        (C::Class(c), C::ObjectUnionOf(ms)) | (C::ObjectUnionOf(ms), C::Class(c))
            if (2..=MAX_CHOICES).contains(&ms.len())
                && ms.iter().all(|m| matches!(m, C::Class(_))) =>
        {
            Some((c, ms))
        }
        _ => None,
    }
}

fn class(c: &C) -> &Class {
    let C::Class(n) = c else {
        unreachable!("checked named union member")
    };
    n
}

struct Plan<'a> {
    covers: Vec<Cover<'a>>,
    choices: Vec<&'a Class>,
    doubled: Vec<&'a ObjectProperty>,
}

impl<'a> Plan<'a> {
    fn members(&self, c: &Class) -> Option<&'a BTreeSet<C>> {
        self.covers.iter().find(|(n, _)| *n == c).map(|(_, ms)| *ms)
    }

    fn read(rows: &[&'a K], limits: &Limits) -> Result<Option<Self>, Error> {
        let mut plan = Self {
            covers: Vec::with_capacity(MAX_CHOICES),
            choices: Vec::with_capacity(MAX_CHOICES),
            doubled: Vec::with_capacity(MAX_CHOICES),
        };
        for (i, &k) in rows.iter().enumerate() {
            if i.is_multiple_of(POLL_AXIOMS) {
                poll(limits)?;
            }
            if let Some((c, ms)) = cover(k) {
                if plan.members(c).is_some()
                    || plan.covers.len() == MAX_CHOICES
                    || matches!(c.as_str(), vocab::OWL_THING | vocab::OWL_NOTHING)
                {
                    return Ok(None);
                }
                for m in ms.iter().map(class) {
                    if !plan.choices.contains(&m) {
                        if plan.choices.len() == MAX_CHOICES {
                            return Ok(None);
                        }
                        plan.choices.push(m);
                    }
                }
                plan.covers.push((c, ms));
            }
            if let K::SubClassOf(C::Class(_), C::ObjectExactCardinality(2, p, Some(_))) = k
                && !plan.doubled.contains(&p.named())
            {
                if plan.doubled.len() == MAX_CHOICES {
                    return Ok(None);
                }
                plan.doubled.push(p.named());
            }
        }
        if plan.doubled.is_empty()
            || plan.covers.is_empty()
            || plan.choices.iter().any(|m| plan.members(m).is_some())
        {
            return Ok(None);
        }
        plan.choices.sort_unstable();
        let mut named_type = None;
        let doubles = |p: &ObjectPropertyExpression| plan.doubled.contains(&p.named());
        for (i, &k) in rows.iter().enumerate() {
            if i.is_multiple_of(128) {
                poll(limits)?;
            }
            if !logical(k) {
                continue;
            }
            let mut nodes = 128usize;
            let valid = match k {
                K::Declaration(_) => true,
                K::SubClassOf(C::Class(_), C::ObjectExactCardinality(2, _, Some(f))) => {
                    matches!(&**f,C::Class(n) if plan.members(n).is_none())
                }
                K::SubClassOf(a, b) => positive(a, &mut nodes) && positive(b, &mut nodes),
                K::EquivalentClasses(cs) => {
                    cover(k).is_some()
                        || (cs.len() == 2 && cs.iter().all(|e| positive(e, &mut nodes)))
                }
                K::DisjointClasses(cs) => {
                    cs.len() <= 64 && cs.iter().all(|e| positive(e, &mut nodes))
                }
                K::SubObjectPropertyOf(SubObjectPropertyExpression::Chain(ps), _)
                    if ps.len() > 64 =>
                {
                    false
                }
                K::SubObjectPropertyOf(sub, sup) => {
                    doubles(sup)
                        || match sub {
                            SubObjectPropertyExpression::Expression(p) => !doubles(p),
                            SubObjectPropertyExpression::Chain(ps) => !ps.iter().any(doubles),
                        }
                }
                K::InverseObjectProperties(a, b) => doubles(a) == doubles(b),
                K::TransitiveObjectProperty(_) | K::SymmetricObjectProperty(_) => true,
                K::FunctionalObjectProperty(p) => !doubles(p),
                K::ClassAssertion(C::Class(n), ind) => {
                    !matches!(ind, Individual::Named(_)) || {
                        // With one asserted class and no other logical uses, a name
                        // can denote any element of its type in a countermodel.
                        *named_type.get_or_insert(n) == n
                    }
                }
                _ => false,
            };
            if !valid {
                return Ok(None);
            }
            // Bound each subsequent expression walk, sort and clone, including
            // the positive-side replacement. Built-in roles have fixed extensions.
            let mut count = 0usize;
            if visit_axiom_entities(k, &mut |e| {
                count += 1;
                if count > 64
                    || e.iri_str().is_some_and(|s| {
                        s.len() > 1024
                            || s.starts_with(dl_reduce::PREFIX)
                            || matches!(
                                s,
                                vocab::OWL_TOP_OBJECT_PROPERTY | vocab::OWL_BOTTOM_OBJECT_PROPERTY
                            )
                    })
                {
                    Err(())
                } else {
                    Ok(())
                }
            })
            .is_err()
            {
                return Ok(None);
            }
        }
        Ok(Some(plan))
    }

    fn selected(&self, c: &Class, fav: &Class) -> Option<&'a C> {
        let ms = self.members(c)?;
        ms.iter().find(|m| class(m) == fav).or_else(|| ms.first())
    }

    fn changes(&self, e: &C) -> bool {
        match e {
            C::Class(n) => self.members(n).is_some(),
            C::ObjectSomeValuesFrom(_, f) => self.changes(f),
            C::ObjectIntersectionOf(cs) => cs.iter().any(|c| self.changes(c)),
            _ => false,
        }
    }

    fn choose(&self, e: &C, fav: &Class) -> C {
        match e {
            C::Class(n) => self.selected(n, fav).unwrap_or(e).clone(),
            C::ObjectSomeValuesFrom(p, f) => C::some(p.clone(), self.choose(f, fav)),
            C::ObjectIntersectionOf(cs) => C::and(cs.iter().map(|c| self.choose(c, fav))),
            _ => unreachable!("checked positive expression"),
        }
    }

    fn arm<'b>(
        &self,
        rows: &[&'b K],
        fav: Option<&Class>,
        meter: &Meter<'_>,
        limits: &Limits,
        owned: &mut Vec<K>,
        kept: &mut Vec<&'b K>,
    ) -> Result<(), Error> {
        // Generated expressions contain at most the checked input's leaves.
        // Admit a copy before cloning it, including larger replacement IRIs.
        let mut emit = |bytes: usize, build: &mut dyn FnMut() -> K| {
            require(meter.grow(bytes), limits)?;
            let k = build();
            require(meter.push(owned, k), limits)
        };
        let inclusion =
            |a: &Class, b: &Class| K::SubClassOf(C::Class(a.clone()), C::Class(b.clone()));
        for (i, &k) in rows.iter().enumerate() {
            if i.is_multiple_of(128) {
                poll(limits)?;
            }
            if let Some((c, ms)) = cover(k) {
                for m in ms.iter().map(class) {
                    emit(m.as_str().len() + c.as_str().len(), &mut || inclusion(m, c))?;
                }
                if fav.is_none() {
                    for &(n, other) in &self.covers {
                        if c != n && ms.is_subset(other) {
                            emit(c.as_str().len() + n.as_str().len(), &mut || inclusion(c, n))?;
                        }
                    }
                }
                continue;
            }
            let bytes = || {
                axiom_copy_bytes(k)
                    .saturating_mul(2)
                    .saturating_add(64 * 1024)
            };
            match (k, fav) {
                (K::SubClassOf(a, C::ObjectExactCardinality(2, p, Some(f))), _) => {
                    emit(axiom_copy_bytes(k) * 2, &mut || {
                        K::SubClassOf(
                            a.clone(),
                            if fav.is_some() {
                                C::ObjectExactCardinality(1, p.clone(), Some(f.clone()))
                            } else {
                                C::ObjectSomeValuesFrom(p.clone(), f.clone())
                            },
                        )
                    })?;
                }
                (K::SubClassOf(a, b), Some(favorite)) if self.changes(b) => {
                    emit(bytes(), &mut || {
                        K::SubClassOf(a.clone(), self.choose(b, favorite))
                    })?;
                }
                (K::EquivalentClasses(cs), Some(favorite))
                    if cs.iter().any(|e| self.changes(e)) =>
                {
                    for a in cs {
                        for b in cs {
                            if a != b {
                                emit(bytes(), &mut || {
                                    K::SubClassOf(a.clone(), self.choose(b, favorite))
                                })?;
                            }
                        }
                    }
                }
                (K::ClassAssertion(C::Class(c), i), Some(favorite))
                    if self.members(c).is_some() =>
                {
                    emit(bytes(), &mut || {
                        K::ClassAssertion(self.selected(c, favorite).unwrap().clone(), i.clone())
                    })?;
                }
                _ => require(meter.push(kept, k), limits)?,
            }
        }
        Ok(())
    }
}

fn positive(c: &C, remaining: &mut usize) -> bool {
    if *remaining == 0 {
        return false;
    }
    *remaining -= 1;
    match c {
        C::Class(_) => true,
        C::ObjectSomeValuesFrom(_, f) => positive(f, remaining),
        C::ObjectIntersectionOf(cs) => {
            !cs.is_empty() && cs.len() <= 32 && cs.iter().all(|x| positive(x, remaining))
        }
        _ => false,
    }
}
fn require(ok: bool, limits: &Limits) -> Result<(), Error> {
    if ok {
        Ok(())
    } else {
        Err(Error::Memory {
            limit: limits.max_memory.unwrap_or(usize::MAX),
            used: usize::MAX,
        })
    }
}

struct Ancestors {
    stamp: Vec<usize>,
    generation: usize,
    queue: Vec<usize>,
    bottom: bool,
}

impl Ancestors {
    fn new(t: &Taxonomy, meter: &Meter<'_>, limits: &Limits) -> Result<Self, Error> {
        let n = t.nodes().len();
        require(meter.grow(n.saturating_mul(2 * size_of::<usize>())), limits)?;
        Ok(Self {
            stamp: vec![0; n],
            generation: 0,
            queue: Vec::with_capacity(n),
            bottom: false,
        })
    }
    fn walk(
        &mut self,
        t: &Taxonomy,
        src: usize,
        limits: &Limits,
        steps: &mut usize,
    ) -> Result<(), Error> {
        self.generation += 1;
        self.bottom = src == taxonomy::BOTTOM_NODE;
        self.queue.clear();
        self.queue.push(src);
        self.stamp[src] = self.generation;
        let mut pos = 0;
        while pos < self.queue.len() {
            for &p in &t.nodes()[self.queue[pos]].parents {
                tick(steps, limits)?;
                if self.stamp[p] != self.generation {
                    self.stamp[p] = self.generation;
                    self.queue.push(p);
                }
            }
            pos += 1;
        }
        Ok(())
    }
    fn has(&self, id: usize) -> bool {
        self.bottom || self.stamp[id] == self.generation
    }
}

fn tick(steps: &mut usize, limits: &Limits) -> Result<(), Error> {
    *steps += 1;
    if steps.is_multiple_of(1024) {
        poll(limits)?;
    }
    Ok(())
}

type Pair<'a> = (&'a Class, &'a Class);

/// Enumerate candidates once from the first upper taxonomy. A member witnessing
/// non-subsumption witnesses it for its union. Later arms only filter surviving pairs.
fn intersect<'a>(
    lower: &'a Taxonomy,
    upper: &Taxonomy,
    plan: &Plan<'_>,
    pending: &mut [bool],
    pairs: &mut Vec<Pair<'a>>,
    meter: &Meter<'_>,
    limits: &Limits,
) -> Result<bool, Error> {
    let mut steps = 0;
    if lower.lookup_entries().len() != upper.lookup_entries().len() {
        return Ok(false);
    }
    for node in lower.nodes() {
        for c in &node.classes {
            tick(&mut steps, limits)?;
            if upper.node_of(c).is_none() {
                return Ok(false);
            }
        }
    }
    let mut hi = Ancestors::new(upper, meter, limits)?;
    let mut lo = Ancestors::new(lower, meter, limits)?;
    let mut slots = pending.iter_mut();
    for (n, node) in lower.nodes().iter().enumerate() {
        for src in &node.classes {
            tick(&mut steps, limits)?;
            if steps > MAX_COMPARE_STEPS {
                return Ok(false);
            }
            let needs_row = slots.next().expect("one slot per original name");
            if !*needs_row {
                continue;
            }
            if n == taxonomy::BOTTOM_NODE {
                *needs_row = false;
                continue;
            }
            let id = if let Some(ms) = plan.members(src) {
                ms.iter()
                    .map(class)
                    .filter_map(|c| upper.node_of(c))
                    .find(|&id| id != taxonomy::BOTTOM_NODE)
            } else {
                upper.node_of(src).filter(|&id| id != taxonomy::BOTTOM_NODE)
            };
            // An upper bottom row allows every target. Wait for a satisfiable
            // witness in another arm instead of allocating a quadratic relation.
            let Some(id) = id else { continue };
            *needs_row = false;
            lo.walk(lower, n, limits, &mut steps)?;
            hi.walk(upper, id, limits, &mut steps)?;
            let mut collect = |idx: usize| -> Result<bool, Error> {
                for candidate in &upper.nodes()[idx].classes {
                    tick(&mut steps, limits)?;
                    let target = lower
                        .node_of(candidate)
                        .expect("checked the complete signature");
                    if !lo.has(target) {
                        if pairs.len() == MAX_PAIRS {
                            return Ok(false);
                        }
                        // The lower run already proves equivalence to its representative.
                        pairs.push((src, &lower.node(target).classes[0]));
                    }
                }
                Ok(true)
            };
            for &idx in &hi.queue {
                if !collect(idx)? {
                    return Ok(false);
                }
            }
        }
    }
    let mut write = 0;
    // Compact each sorted-by-source group in place, after intersecting with
    // every satisfiable member's subsumer set. Empty members impose no test.
    let mut start = 0;
    while start < pairs.len() {
        if steps > MAX_COMPARE_STEPS {
            return Ok(false);
        }
        let src = pairs[start].0;
        let end = start + pairs[start..].partition_point(|p| p.0 == src);
        let mut last = end;
        let mut filter = |member: &Class| -> Result<(), Error> {
            let id = upper.node_of(member).unwrap();
            if id == taxonomy::BOTTOM_NODE {
                return Ok(());
            }
            hi.walk(upper, id, limits, &mut steps)?;
            let mut keep = start;
            for i in start..last {
                tick(&mut steps, limits)?;
                if hi.has(upper.node_of(pairs[i].1).unwrap()) {
                    pairs[keep] = pairs[i];
                    keep += 1;
                }
            }
            last = keep;
            Ok(())
        };
        if let Some(ms) = plan.members(src) {
            for member in ms {
                filter(class(member))?;
            }
        } else {
            filter(src)?;
        }
        pairs.copy_within(start..last, write);
        write += last - start;
        start = end;
    }
    pairs.truncate(write);
    Ok(true)
}

struct Proof<'l> {
    limits: &'l Limits,
    admitted: &'l std::sync::Arc<AtomicUsize>,
    peak: Cell<usize>,
    held: usize,
}
impl Proof<'_> {
    fn accept(&self, used: usize) -> bool {
        let mut paid = self.admitted.load(Ordering::Relaxed);
        let f = self
            .limits
            .charge
            .as_deref()
            .map(|f| f as &(dyn Fn(usize) -> bool + Sync));
        if !cover_memory(used, self.limits.max_memory, f, &mut paid) {
            return false;
        }
        self.admitted.store(paid, Ordering::Relaxed);
        self.peak.set(self.peak.get().max(used));
        true
    }

    fn run(
        &self,
        sat: &mut Saturation,
        rows: &[&K],
        beside: usize,
        horn: bool,
    ) -> Result<Option<(Taxonomy, Stats)>, Error> {
        let mut peak = self.peak.get();
        sat.skip_dl = horn;
        let r = sat.run(
            rows,
            None,
            self.held.saturating_add(beside),
            self.limits,
            self.admitted,
            &mut peak,
            true,
            AttemptProvenance::Ineligible,
        );
        sat.skip_dl = false;
        self.peak.set(peak);
        let outcome = match r {
            Err(Error::Incomplete(_)) => return Ok(None),
            other => other?,
        };
        match outcome {
            (true, Some(t), stats)
                if sat.excluded.is_empty()
                    && sat.partial.is_none()
                    && !sat.rooted_declined
                    && (!horn || stats.dl_work == 0) =>
            {
                self.peak.set(self.peak.get().max(stats.peak_memory));
                Ok(Some((t, stats)))
            }
            _ => Ok(None),
        }
    }

    fn horn(
        &self,
        plan: &Plan<'_>,
        rows: &[&K],
        fav: Option<&Class>,
        meter: &Meter<'_>,
        sat: &mut Saturation,
    ) -> Result<Option<(Taxonomy, Stats)>, Error> {
        let mark = meter.mark();
        let mut owned = Vec::new();
        let mut kept = Vec::new();
        plan.arm(rows, fav, meter, self.limits, &mut owned, &mut kept)?;
        for (i, k) in owned.iter().enumerate() {
            if i.is_multiple_of(POLL_AXIOMS) {
                poll(self.limits)?;
            }
            require(meter.push(&mut kept, k), self.limits)?;
        }
        let r = self.run(sat, &kept, meter.mark(), true)?;
        let beside = meter.mark();
        drop(kept);
        drop(owned);
        meter.settle(mark, 0, 0);
        Ok(r.map(|(t, mut s)| {
            s.memory = s.memory.saturating_sub(beside);
            (t, s)
        }))
    }

    fn prove(
        &self,
        plan: &Plan<'_>,
        rows: &[&K],
        sat: &mut Saturation,
    ) -> Result<Option<(Taxonomy, Stats)>, Error> {
        let limits = self.limits;
        let admit = |n: usize| self.accept(self.held.saturating_add(n));
        let meter = Meter::new(Some(&admit));
        require(meter.grow(PLAN_BYTES), limits)?;
        let Some((lower, mut stats)) = self.horn(plan, rows, None, &meter, sat)? else {
            return Ok(None);
        };
        require(meter.grow(stats.memory.saturating_sub(self.held)), limits)?;
        let lower_mark = meter.mark();
        require(meter.grow(MAX_PAIRS * size_of::<Pair<'_>>()), limits)?;
        let mut pairs = Vec::with_capacity(MAX_PAIRS);
        let names = lower.lookup_entries().len() + 2;
        require(meter.grow(names), limits)?;
        let mut pending = vec![true; names];
        let has_pending = |pending: &[bool]| -> Result<bool, Error> {
            for chunk in pending.chunks(POLL_AXIOMS) {
                poll(limits)?;
                if chunk.contains(&true) {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        // Each temporary classifier starts with the top/bottom interner and
        // reference-counted control state. Only one is live beside the lower run.
        require(
            meter.grow(Interner::EMPTY_INIT_BYTES + size_of::<Saturation>()),
            limits,
        )?;
        for fav in &plan.choices {
            poll(limits)?;
            let mark = meter.mark();
            let Some((upper, arm)) =
                self.horn(plan, rows, Some(fav), &meter, &mut Saturation::new())?
            else {
                return Ok(None);
            };
            require(meter.grow(upper.estimated_bytes()), limits)?;
            stats.conclusions = stats.conclusions.saturating_add(arm.conclusions);
            stats.index += arm.index;
            stats.saturation += arm.saturation;
            stats.marking += arm.marking;
            stats.taxonomy += arm.taxonomy;
            if !intersect(
                &lower,
                &upper,
                plan,
                &mut pending,
                &mut pairs,
                &meter,
                limits,
            )? {
                return Ok(None);
            }
            drop(upper);
            meter.settle(mark, 0, 0);
            if pairs.is_empty() && !has_pending(&pending)? {
                break;
            }
        }
        if has_pending(&pending)? {
            return Ok(None);
        }
        if !pairs.is_empty() {
            if pairs.len() > MAX_CHOICES {
                return Ok(None);
            }
            let mut seed = Vec::new();
            for &(a, b) in &pairs {
                for c in [a, b] {
                    if !seed.contains(&c) {
                        require(meter.push(&mut seed, c), limits)?;
                    }
                }
            }
            let stopped = Cell::new(None);
            let stop = || {
                let err = poll(limits).err();
                let halt = err.is_some();
                if halt {
                    stopped.set(err);
                }
                halt
            };
            let module = match crate::transform::bottom_module_refs(rows, &seed, &stop, &meter) {
                Ok(Some(rs)) => rs,
                Err(crate::transform::Stopped::Caller) => return Err(stopped.take().unwrap()),
                _ => return Ok(None),
            };
            let Some((t, arm)) = self.run(&mut Saturation::new(), &module, meter.mark(), false)?
            else {
                return Ok(None);
            };
            require(meter.grow(t.estimated_bytes()), limits)?;
            let mut walk = Ancestors::new(&t, &meter, limits)?;
            let mut steps = 0;
            for &(a, b) in &pairs {
                let (Some(x), Some(y)) = (t.node_of(a), t.node_of(b)) else {
                    return Ok(None);
                };
                walk.walk(&t, x, limits, &mut steps)?;
                if walk.has(y) {
                    return Ok(None);
                }
            }
            stats.dl_work = arm.dl_work;
            stats.clauses = arm.clauses;
            stats.dl_stored = arm.dl_stored;
            stats.dl_contexts = arm.dl_contexts;
            stats.dl_tests = arm.dl_tests;
            stats.dl_tests_held = arm.dl_tests_held;
            stats.dl_testing = arm.dl_testing;
            stats.conclusions = stats.conclusions.saturating_add(arm.conclusions);
            stats.index += arm.index;
            stats.saturation += arm.saturation;
            stats.marking += arm.marking;
            stats.taxonomy += arm.taxonomy;
        }
        drop(pairs);
        drop(pending);
        // Only the cover plan, lower taxonomy and its saturation survive the proof.
        meter.settle(lower_mark, 0, 0);
        let mut paid = self.admitted.load(Ordering::Relaxed);
        let mut peak = self.peak.get();
        let mut scratch = PostRunScratch {
            base: self.held.saturating_add(meter.mark()),
            peak: &mut peak,
            paid: &mut paid,
            limits,
            charge: limits.charge.as_deref().map(|f| f as _),
            check_stop: true,
            scratch: 0,
        };
        let outside = dl_reduce::Reduction::outside_el(rows, &[], &mut scratch);
        self.admitted.store(paid, Ordering::Relaxed);
        self.peak.set(peak);
        stats.outside_el = outside?;
        stats.tier = stats.outside_el.tier();
        stats.peak_memory = peak;
        stats.added = sat.source_len.unwrap_or(rows.len());
        Ok(Some((lower, stats)))
    }
}

pub(super) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    held: usize,
    limits: &Limits,
    admitted: &std::sync::Arc<AtomicUsize>,
    peak: &mut usize,
) -> Result<Option<(Taxonomy, Stats)>, Error> {
    for (i, &k) in rows.iter().enumerate() {
        if i.is_multiple_of(POLL_AXIOMS) {
            poll(limits)?;
        }
        if cover(k).is_some() {
            let planning = Proof {
                limits,
                admitted,
                held,
                peak: Cell::new(*peak),
            };
            let live = sat.pre_plan_live_bytes_poll(held, limits)?;
            if !planning.accept(live.saturating_add(PLAN_BYTES)) {
                return Ok(None);
            }
            *peak = (*peak).max(planning.peak.get());
            let Some(plan) = Plan::read(rows, limits)? else {
                return Ok(None);
            };
            sat.reset_empty();
            sat.excluded = Vec::new();
            sat.dirty = true;
            let proof = Proof {
                limits,
                admitted,
                held,
                peak: Cell::new(*peak),
            };
            // The generated axioms can repeat even when the caller owns a distinct
            // input. The certificate always rebuilds its lower run after an edit.
            let distinct = std::mem::take(&mut sat.distinct_axioms);
            let incremental = std::mem::take(&mut sat.incremental_intent);
            let r = proof.prove(&plan, rows, sat);
            sat.distinct_axioms = distinct;
            sat.incremental_intent = incremental;
            sat.reduced = true;
            *peak = (*peak).max(proof.peak.get());
            return r;
        }
    }
    Ok(None)
}

#[cfg(test)]
pub(super) fn eligible_for_test(rows: &[&K]) -> bool {
    Plan::read(rows, &Limits::default()).unwrap().is_some()
}

#[test]
fn cover_plan_admission_includes_state_from_a_kept_el_run() {
    let input = crate::ofn_read::parse(
        "Prefix(:=<urn:cover:>) Ontology(
           SubClassOf(:A :B)
           SubClassOf(:B :C)
           EquivalentClasses(:U ObjectUnionOf(:A :B))
           SubClassOf(:D ObjectExactCardinality(2 :r :F)))",
    )
    .unwrap();
    let rows: Vec<_> = input.axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut sat = Saturation::new();
    sat.classify(&rows[..1], None, &limits).unwrap();
    sat.classify(
        &rows[..2],
        Some(Changes {
            added: &rows[1..2],
            removed: &[],
        }),
        &limits,
    )
    .unwrap();
    let roots = sat.last_roots.capacity() * size_of::<Ex>();
    assert!(roots > 0 && sat.retained_taxonomy.is_some());
    let live = sat.retained_bytes(0, roots, sat.worlds_bytes());
    let mut peak = 0;
    let result = classify(
        &mut sat,
        &rows,
        0,
        &Limits {
            max_memory: Some(live + PLAN_BYTES - 1),
            ..limits
        },
        &std::sync::Arc::default(),
        &mut peak,
    );
    assert!(matches!(result, Ok(None)));
    assert_eq!(
        peak, 0,
        "the plan must be refused before resetting the kept run"
    );
    assert!(sat.retained_taxonomy.is_some());
}
