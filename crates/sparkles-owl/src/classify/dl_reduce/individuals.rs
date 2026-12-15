//! Exact retraction of named ABox subjects. Every moved occurrence is a row
//! in its profile. Equal profiles have identical images at the representative,
//! and transposing the two subjects preserves the original logical row set.
//! Extending a projected model by interpreting each omitted name at its image
//! preserves every axiom. The transposition separately proves that named type
//! queries can use the representative's context. Neither proof derives equality.
use super::super::certified::Session;
use super::super::*;
use crate::transform::Meter;
use AxiomKind as K;
use ClassExpression as C;
use Individual::Named;

pub(in crate::classify) fn enabled(_limits: &Limits) -> bool {
    #[cfg(test)]
    if !_limits.individual_abstraction || _limits.rooted_merge() || _limits.rooted_eq_split() {
        return false;
    }
    true
}

/// Constant-time hints for a disjunctive ontology with named assertions.
pub(in crate::classify) fn trigger(ax: &K) -> bool {
    let choice = |c: &C| {
        matches!(c, C::ObjectUnionOf(cs) if cs.len() > 1)
            || matches!(c, C::ObjectOneOf(ns) if ns.len() > 1)
    };
    match ax {
        K::SubClassOf(_, c) | K::ObjectPropertyDomain(_, c) | K::ObjectPropertyRange(_, c) => {
            choice(c)
        }
        K::EquivalentClasses(cs) if cs.len() == 2 => cs.iter().any(choice),
        _ => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fact<'a> {
    Declared,
    Type(&'a Class),
    Out(&'a ObjectProperty, &'a NamedIndividual),
    In(&'a ObjectProperty, &'a NamedIndividual),
}

#[derive(Default)]
pub(in crate::classify) struct Copies {
    pub(in crate::classify) names: Vec<(NamedIndividual, Ex)>,
    pub(in crate::classify) bytes: usize,
}

#[derive(Debug)]
enum Stop {
    Decline,
    Caller(Error),
}

// A unit covers sixteen entry visits. Search and sort debit a bound on
// comparisons, and vector growth debits the entries a relocation can copy.
struct Work<'a> {
    limits: &'a Limits,
    reads: usize,
    cap: usize,
}

impl Work<'_> {
    fn tick(&mut self, n: usize) -> Result<(), Stop> {
        let before = self.reads;
        self.reads = self
            .reads
            .saturating_add(n)
            .min(self.cap.saturating_mul(16));
        if before == 0 || before / 512 != self.reads / 512 {
            poll(self.limits).map_err(Stop::Caller)?;
        }
        if self.units() >= self.cap {
            return Err(Stop::Decline);
        }
        Ok(())
    }

    fn units(&self) -> usize {
        self.reads.div_ceil(16)
    }

    fn sort<T: Ord>(&mut self, v: &mut [T], entries: usize) -> Result<(), Stop> {
        let n = v.len();
        if n < 2 {
            return Ok(());
        }
        // Heap construction descends at most the sum of the node heights,
        // less than n. Removing each root descends at most floor(log2(end))
        // levels in the remaining heap. Count those levels by depth.
        let mut levels = n;
        for depth in 1..=n.ilog2() {
            levels = levels.saturating_add(n - (1 << depth));
        }
        let per_level = entries.saturating_mul(2).saturating_add(1);
        self.tick(levels.saturating_mul(per_level).saturating_add(n - 1))?;
        certified::sort(v, self.limits).map_err(Stop::Caller)
    }

    fn find<T: Ord>(&mut self, v: &[T], key: &T) -> Result<Option<usize>, Stop> {
        self.tick(2 + v.len().checked_ilog2().unwrap_or(0) as usize)?;
        Ok(v.binary_search(key).ok())
    }

    fn push<T>(&mut self, mem: &Meter<'_>, v: &mut Vec<T>, item: T) -> Result<(), Stop> {
        if v.len() == v.capacity() {
            self.tick(v.len())?;
        }
        mem.push(v, item).then_some(()).ok_or(Stop::Decline)
    }
}

// Bound the recursion between leaves of the subsequent typed occurrence
// visitor, including nested empty constructors. Decline every data expression.
fn expression(c: &C, work: &mut Work<'_>, left: &mut usize) -> Result<(), Stop> {
    work.tick(1)?;
    if *left == 0 {
        return Err(Stop::Decline);
    }
    *left -= 1;
    match c {
        C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => {
            for child in cs {
                expression(child, work, left)?;
            }
        }
        C::ObjectComplementOf(c)
        | C::ObjectSomeValuesFrom(_, c)
        | C::ObjectAllValuesFrom(_, c)
        | C::ObjectMinCardinality(_, _, Some(c))
        | C::ObjectMaxCardinality(_, _, Some(c))
        | C::ObjectExactCardinality(_, _, Some(c)) => expression(c, work, left)?,
        C::Class(_)
        | C::ObjectOneOf(_)
        | C::ObjectHasValue(..)
        | C::ObjectHasSelf(_)
        | C::ObjectMinCardinality(_, _, None)
        | C::ObjectMaxCardinality(_, _, None)
        | C::ObjectExactCardinality(_, _, None) => (),
        _ => return Err(Stop::Decline),
    }
    Ok(())
}

struct Plan<'a> {
    rows: Vec<&'a K>,
    members: Vec<(&'a NamedIndividual, &'a NamedIndividual)>,
    eligible: usize,
    groups: usize,
}

fn plan<'a>(rows: &[&'a K], mem: &Meter<'_>, work: &mut Work<'_>) -> Result<Plan<'a>, Stop> {
    let mut typed = Vec::new();
    let mut pinned = Vec::new();
    let mut max_row_entries = 0;
    for &ax in rows {
        work.tick(1)?;
        if !logical(ax) {
            continue;
        }
        let mut left = 64;
        let profile = match ax {
            K::ClassAssertion(C::Class(_), Named(n)) => {
                work.push(mem, &mut typed, n)?;
                true
            }
            K::Declaration(Entity::NamedIndividual(_))
            | K::ObjectPropertyAssertion(
                ObjectPropertyExpression::Property(_),
                Named(_),
                Named(_),
            ) => true,
            K::SubClassOf(a, b) => {
                expression(a, work, &mut left)?;
                expression(b, work, &mut left)?;
                false
            }
            K::EquivalentClasses(cs) => {
                for c in cs {
                    expression(c, work, &mut left)?;
                }
                false
            }
            K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => {
                for c in cs {
                    expression(c, work, &mut left)?;
                }
                false
            }
            K::ClassAssertion(c, _)
            | K::ObjectPropertyDomain(_, c)
            | K::ObjectPropertyRange(_, c) => {
                expression(c, work, &mut left)?;
                false
            }
            K::Declaration(
                Entity::Class(_) | Entity::ObjectProperty(_) | Entity::AnnotationProperty(_),
            )
            | K::DifferentIndividuals(_)
            | K::SameIndividual(_)
            | K::NegativeObjectPropertyAssertion(..)
            | K::ObjectPropertyAssertion(..)
            | K::SubObjectPropertyOf(..)
            | K::EquivalentObjectProperties(_)
            | K::DisjointObjectProperties(_)
            | K::InverseObjectProperties(..)
            | K::FunctionalObjectProperty(_)
            | K::InverseFunctionalObjectProperty(_)
            | K::SymmetricObjectProperty(_)
            | K::AsymmetricObjectProperty(_)
            | K::ReflexiveObjectProperty(_)
            | K::IrreflexiveObjectProperty(_)
            | K::TransitiveObjectProperty(_) => false,
            _ => return Err(Stop::Decline),
        };
        let mut row_entries = 1 + (64 - left);
        visit_axiom_entities(ax, &mut |e| {
            work.tick(1)?;
            row_entries += 1;
            if e.iri_str().is_some_and(|s| {
                s.len() > 256
                    || s.starts_with(super::PREFIX)
                    || matches!(
                        s,
                        crate::vocab::OWL_TOP_OBJECT_PROPERTY
                            | crate::vocab::OWL_BOTTOM_OBJECT_PROPERTY
                    )
            }) {
                return Err(Stop::Decline);
            }
            match e {
                EntityRef::NamedIndividual(n) if index::is_anonymous(n) => Err(Stop::Decline),
                EntityRef::NamedIndividual(n) if !profile => work.push(mem, &mut pinned, n),
                EntityRef::AnonymousIndividual => Err(Stop::Decline),
                _ => Ok(()),
            }
        })?;
        max_row_entries = max_row_entries.max(row_entries);
    }
    work.sort(&mut typed, 1)?;
    work.sort(&mut pinned, 1)?;
    let mut candidates = Vec::new();
    let mut typed_names = 0usize;
    let mut previous = None;
    for n in typed {
        work.tick(1)?;
        if previous == Some(n) {
            continue;
        }
        previous = Some(n);
        typed_names += 1;
        if work.find(&pinned, &n)?.is_none() {
            work.push(mem, &mut candidates, n)?;
        }
    }
    // An edge with two candidates fixes both of them, including a self edge.
    // Decide this against the same candidate set for every edge.
    let mut joined = Vec::new();
    for &ax in rows {
        work.tick(1)?;
        if let K::ObjectPropertyAssertion(_, Named(a), Named(b)) = ax
            && work.find(&candidates, &a)?.is_some()
            && work.find(&candidates, &b)?.is_some()
        {
            work.push(mem, &mut joined, a)?;
            work.push(mem, &mut joined, b)?;
        }
    }
    work.sort(&mut joined, 1)?;
    let mut incidences = Vec::new();
    for &ax in rows {
        work.tick(1)?;
        let mut add = |n, fact| -> Result<(), Stop> {
            if work.find(&candidates, &n)?.is_some() && work.find(&joined, &n)?.is_none() {
                work.push(mem, &mut incidences, (n, fact))?;
            }
            Ok(())
        };
        match ax {
            K::ClassAssertion(C::Class(c), Named(n)) => add(n, Fact::Type(c))?,
            K::Declaration(Entity::NamedIndividual(n)) => add(n, Fact::Declared)?,
            K::ObjectPropertyAssertion(
                ObjectPropertyExpression::Property(p),
                Named(a),
                Named(b),
            ) => {
                add(a, Fact::Out(p, b))?;
                add(b, Fact::In(p, a))?;
            }
            _ => (),
        }
    }
    work.sort(&mut incidences, 1)?;
    let mut facts = Vec::new();
    let mut ranges = Vec::new();
    let mut i = 0;
    let mut width = 0;
    while let Some(&(n, _)) = incidences.get(i) {
        let start = facts.len();
        while let Some(&(other, f)) = incidences.get(i) {
            work.tick(1)?;
            if other != n {
                break;
            }
            if facts.len() == start || facts.last() != Some(&f) {
                work.push(mem, &mut facts, f)?;
            }
            i += 1;
        }
        let len = facts.len() - start;
        if len <= 16 {
            width = width.max(len);
            work.push(mem, &mut ranges, (start..facts.len(), n))?;
        }
    }
    let mut profiles = Vec::new();
    for (r, n) in ranges {
        work.tick(1)?;
        work.push(mem, &mut profiles, (&facts[r], n))?;
    }
    work.sort(&mut profiles, width + 1)?;
    let eligible = profiles.len();
    let mut groups = 0;
    let mut head: Option<(_, _, bool)> = None;
    let mut members = Vec::new();
    for (fs, n) in profiles {
        work.tick(1 + fs.len())?;
        match &mut head {
            Some((prev, rep, has_twin)) if *prev == fs => {
                groups += usize::from(!*has_twin);
                *has_twin = true;
                work.push(mem, &mut members, (n, *rep))?;
            }
            _ => head = Some((fs, n, false)),
        }
    }
    if members.is_empty() || members.len() < typed_names.div_ceil(4) {
        return Err(Stop::Decline);
    }
    // Within a profile, the members already follow name order.
    if groups > 1 {
        work.sort(&mut members, 1)?;
    }
    let mut kept = Vec::new();
    let mut omitted = 0;
    for &ax in rows {
        work.tick(1)?;
        let mut moved = |n: &NamedIndividual| -> Result<bool, Stop> {
            work.tick(2 + members.len().ilog2() as usize)?;
            Ok(members.binary_search_by(|(m, _)| (*m).cmp(n)).is_ok())
        };
        let omit = match ax {
            K::ClassAssertion(C::Class(_), Named(n))
            | K::Declaration(Entity::NamedIndividual(n)) => moved(n)?,
            K::ObjectPropertyAssertion(_, Named(a), Named(b)) => moved(a)? || moved(b)?,
            _ => false,
        };
        if omit {
            omitted += 1;
        } else if logical(ax) {
            work.push(mem, &mut kept, ax)?;
        }
    }
    if omitted < rows.len().div_ceil(16) {
        return Err(Stop::Decline);
    }
    // Interning and inference order in the projected solver follow these rows.
    work.sort(&mut kept, max_row_entries)?;
    Ok(Plan {
        rows: kept,
        members,
        eligible,
        groups,
    })
}

#[derive(Default)]
pub(in crate::classify) struct Effort {
    pub(in crate::classify) planning: usize,
    pub(in crate::classify) discarded: usize,
}

pub(in crate::classify) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    changes: Option<Changes<'_>>,
    session: &Session<'_>,
    effort: &mut Effort,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let start = Instant::now();
    let limits = session.limits;
    let cap = limits.dl_work.unwrap_or(DL_WORK_BOUND).min(
        limits
            .dl_attempt_work
            .filter(|&n| n != 0)
            .unwrap_or(usize::MAX),
    );
    let mut work = Work {
        limits,
        reads: 0,
        cap,
    };
    let retained = match sat.pre_plan_live_bytes_with_tick(session.held, &mut |n| work.tick(n)) {
        Ok(live) => live,
        Err(Stop::Decline) => {
            effort.planning = work.units();
            return Ok(None);
        }
        Err(Stop::Caller(e)) => return Err(e),
    };
    let accept = |n| {
        retained
            .checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let mem = Meter::new(Some(&accept));
    let mut prepare = || -> Result<_, Stop> {
        let plan = plan(rows, &mem, &mut work)?;
        mem.settle(0, 0, vec_bytes(&plan.members) + vec_bytes(&plan.rows));
        let mut copies = Copies::default();
        for &(name, _) in &plan.members {
            // Includes the two post-run context lookups and the name copy.
            work.tick(4 + name.as_str().len().div_ceil(16))?;
            if !mem.grow(name.as_str().len()) {
                return Err(Stop::Decline);
            }
            copies.bytes += name.as_str().len();
            work.push(&mem, &mut copies.names, (name.clone(), 0))?;
        }
        copies.bytes += vec_bytes(&copies.names);
        Ok((plan, copies))
    };
    let prepared = prepare();
    effort.planning = work.units();
    let (plan, mut copies) = match prepared {
        Ok(p) => p,
        Err(Stop::Decline) => return Ok(None),
        Err(Stop::Caller(e)) => return Err(e),
    };
    let remaining = cap - work.units();
    let bounded = Limits {
        dl_work: Some(remaining),
        dl_attempt_work: Some(remaining),
        ..limits.clone()
    };
    // Run in isolation so a failed projection never mutates the original
    // contexts or consumes an edit meant for their index.
    if !mem.grow(Interner::EMPTY_INIT_BYTES + size_of::<Saturation>() + 6 * size_of::<usize>()) {
        return Ok(None);
    }
    let spent = std::sync::Arc::new(AtomicUsize::new(0));
    let mut component = Saturation::new();
    component.module_work = Some(spent.clone());
    component.module_work_limit = Some(remaining);
    let beside = retained - session.held + mem.mark();
    let arm = Session {
        limits: &bounded,
        admitted: session.admitted,
        held: session.held,
        peak: std::cell::Cell::new(session.peak.get()),
        defer: std::cell::Cell::new(false),
    };
    let planning = start.elapsed();
    let result = arm.exact(&mut component, &plan.rows, None, beside, false);
    let assembly = Instant::now();
    session.peak.set(arm.peak.get());
    effort.discarded = spent.load(Ordering::Relaxed);
    let Some((ok, tax, mut stats)) = result? else {
        return Ok(None);
    };
    debug_assert!(effort.discarded <= remaining);
    if stats.dl_work == 0 && !stats.bounds_certified {
        return Ok(None);
    }
    for (i, ((_, ex), &(_, rep))) in copies.names.iter_mut().zip(&plan.members).enumerate() {
        if i.is_multiple_of(128) {
            poll(limits)?;
        }
        let Some(id) = component.interner.individuals.get(rep) else {
            return Ok(None);
        };
        let Some(e) = component.interner.get(&Node::Nominal(id)) else {
            return Ok(None);
        };
        if !component.interner.met_individuals[id as usize] || !component.has_context(e) {
            return Ok(None);
        }
        *ex = e;
    }
    poll(limits)?;
    stats.index += planning + assembly.elapsed();
    stats.abox_individuals = copies.names.len();
    stats.abox_candidates = plan.eligible;
    stats.abox_groups = plan.groups;
    stats.abox_work = effort.planning;
    stats.abox_discarded_dl_work = effort.discarded.saturating_sub(stats.dl_work);
    stats.memory = stats.memory.saturating_sub(beside) + copies.bytes;
    stats.peak_memory = session.peak.get();
    stats.added = changes.map_or(rows.len(), |c| c.added.len());
    stats.removed = changes.map_or(0, |c| c.removed.len());
    component.type_copies = copies;
    component.module_work = None;
    component.module_work_limit = None;
    component.query_cache_parent = sat.query_cache_parent.clone();
    component.distinct_axioms = sat.distinct_axioms;
    component.incremental_intent = sat.incremental_intent;
    *sat = component;
    Ok(Some((ok, tax, stats)))
}

#[cfg(test)]
mod tests;
