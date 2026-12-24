//! A one-sided witness certificate for private existential assertions.
//!
//! O entails the retained rows K. Conversely, in any model of the first
//! upper W, forget the anonymous group names, place each private subject
//! anywhere and add a p edge to its group's element. All the required
//! restrictions hold *at that element*. No other semantic use observes
//! the new edges, except retained positive outer assertions which remain
//! true. Thus W counterexamples on the old classes and retained names
//! survive in O. A counterexample at Thing can host any detached subject.
//! Only O may settle the remaining questions.

use super::*;
use crate::vocab;
use ObjectPropertyExpression::Property;

const MIN_ASSERTIONS: usize = 256;
const RETRY_ROWS: usize = 4096;

pub(crate) fn enabled(count: usize) -> bool {
    count >= MIN_ASSERTIONS && std::env::var_os("SPARKLES_OWL_NO_PRIVATE_ABOX").is_none()
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
struct Requirement<'a> {
    outer: &'a ObjectProperty,
    source: &'a Class,
    inner: &'a ObjectProperty,
    goal: &'a Class,
    subject: &'a NamedIndividual,
}

fn requirement(k: &K) -> Option<Requirement<'_>> {
    let K::ClassAssertion(C::ObjectSomeValuesFrom(Property(outer), f), Individual::Named(subject)) =
        k
    else {
        return None;
    };
    let C::ObjectIntersectionOf(cs) = f.as_ref() else {
        return None;
    };
    if cs.len() != 2 {
        return None;
    }
    let ((C::Class(source), C::ObjectSomeValuesFrom(Property(inner), g))
    | (C::ObjectSomeValuesFrom(Property(inner), g), C::Class(source))) = (cs.first()?, cs.last()?)
    else {
        return None;
    };
    let C::Class(goal) = g.as_ref() else {
        return None;
    };
    Some(Requirement {
        outer,
        source,
        inner,
        goal,
        subject,
    })
}

pub(crate) fn trigger(k: &K) -> bool {
    requirement(k).is_some()
}

#[derive(Default)]
pub(super) struct Trial {
    retry: bool,
    pub(super) clash: Cell<bool>,
}

#[cfg(test)]
thread_local! {
    static ATTEMPTS: Cell<usize> = const { Cell::new(0) };
}

pub(crate) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    effort: &mut Effort,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    #[cfg(test)]
    ATTEMPTS.update(|n| n + 1);
    let retained = sat.pre_plan_live_bytes_poll(session.held, session.limits)?;
    for retry in [false, true] {
        poll(session.limits)?;
        let trial = Trial {
            retry,
            ..Trial::default()
        };
        let answer = classify_inner(
            sat,
            rows,
            session,
            retained,
            true,
            effort,
            false,
            None,
            Some(&trial),
        )?;
        if answer.is_some() || !trial.clash.get() {
            return Ok(answer);
        }
    }
    Ok(None)
}

type Pair<'a> = (&'a ObjectProperty, &'a Class);

/// Insertion IDs are local to the scan. Rank the distinct typed pairs
/// once, so sorting requirements preserves the original lexical order.
#[derive(Default)]
struct Pairs<'a> {
    ids: FxHashMap<Pair<'a>, u32>,
    keys: Vec<Pair<'a>>,
}

impl<'a> Pairs<'a> {
    fn id(&mut self, key: Pair<'a>, tmp: &mut Held<'_>, s: &Scratch<'_>) -> Result<u32, ScanStop> {
        if let Some(&id) = self.ids.get(&key) {
            return Ok(id);
        }
        let id = tmp.map_entry(&mut self.ids, key, s)?;
        *id = u32::try_from(self.keys.len()).map_err(|_| ScanStop::Over)?;
        tmp.push_vec(&mut self.keys, key, s)?;
        Ok(*id)
    }

    fn rank(&mut self, tmp: &mut Held<'_>, s: &Scratch<'_>) -> Result<Vec<u32>, ScanStop> {
        dl_rules::sort_polled(&mut self.keys, &mut |_| s.scan_step())?;
        let mut ranks = Vec::new();
        tmp.reserve_vec(&mut ranks, self.keys.len(), s)?;
        for _ in &self.keys {
            s.scan_step()?;
            ranks.push(0);
        }
        for (i, key) in self.keys.iter().enumerate() {
            s.scan_step()?;
            ranks[self.ids[key] as usize] = i as u32;
        }
        Ok(ranks)
    }
}

pub(super) struct Plan<'a> {
    sources: Vec<(&'a Class, usize)>,
    inner: Vec<Pair<'a>>,
    requirements: Vec<u32>,
    removed: Vec<u64>,
    pub(super) subjects: Vec<&'a NamedIndividual>,
    pub(super) roles: Vec<ObjectProperty>,
    pub(super) declarations: Vec<K>,
    pub(super) groups: usize,
    retry: bool,
}

impl<'a> Plan<'a> {
    pub(super) fn build(rows: &[&'a K], trial: &Trial, s: &Scratch<'_>) -> Result<Self, ScanStop> {
        let mut scratch = Held::new(s.meter);
        let mut subjects = Vec::new();
        let mut private = FxHashSet::default();
        let mut tuples = Vec::new();
        let mut sources = Pairs::default();
        let mut inner = Pairs::default();
        let mut outer = FxHashSet::default();
        let mut missing = FxHashSet::default();
        let mut properties = FxHashSet::default();
        let mut removed = Vec::new();
        s.reserve(&mut removed, rows.len().div_ceil(64))?;
        for _ in 0..rows.len().div_ceil(64) {
            s.scan_step()?;
            removed.push(0u64);
        }
        for (i, &ax) in rows.iter().enumerate() {
            s.scan_step()?;
            if let Some(q) = requirement(ax) {
                if [q.outer, q.inner].iter().any(|p| {
                    matches!(
                        p.as_str(),
                        vocab::OWL_TOP_OBJECT_PROPERTY | vocab::OWL_BOTTOM_OBJECT_PROPERTY
                    )
                }) || [q.source, q.goal]
                    .iter()
                    .any(|c| matches!(c.as_str(), vocab::OWL_THING | vocab::OWL_NOTHING))
                {
                    return Err(ScanStop::Over);
                }
                scratch.insert_set(&mut outer, q.outer.as_str(), s)?;
                removed[i / 64] |= 1 << (i % 64);
                if !scratch.insert_set(&mut private, q.subject.as_str(), s)? {
                    return Err(ScanStop::Over);
                }
                s.push(&mut subjects, q.subject)?;
                let group = sources.id((q.outer, q.source), &mut scratch, s)?;
                let pair = inner.id((q.inner, q.goal), &mut scratch, s)?;
                scratch.push_vec(&mut tuples, (group, pair, q.subject), s)?;
            }
        }
        settlement::sort_unique(&mut subjects, s)?;
        if subjects.len() != tuples.len() || subjects.is_empty() {
            return Err(ScanStop::Over);
        }
        // The second pass sees the complete private and outer sets. Check
        // every candidate entity, sharing the checks for repeated pairs.
        let reserved = |iri: &str| {
            iri.starts_with(dl_reduce::PREFIX)
                || guarded::ours(iri)
                || iri.starts_with(index::ANONYMOUS)
        };
        for n in &subjects {
            s.scan_step()?;
            if reserved(n.as_str()) || outer.contains(n.as_str()) {
                return Err(ScanStop::Over);
            }
        }
        for (is_inner, pairs) in [(false, &sources), (true, &inner)] {
            for &(p, c) in &pairs.keys {
                s.scan_step()?;
                if reserved(c.as_str())
                    || reserved(p.as_str())
                    || private.contains(c.as_str())
                    || private.contains(p.as_str())
                    || outer.contains(c.as_str())
                    || (is_inner && outer.contains(p.as_str()))
                {
                    return Err(ScanStop::Over);
                }
                scratch.insert_set(&mut properties, p, s)?;
                scratch.insert_set(&mut missing, c, s)?;
            }
        }
        // No anonymous input or reserved names: anonymous labels generated
        // below are fresh even in the normalizer's internal name space.
        for (i, &ax) in rows.iter().enumerate() {
            s.scan_step()?;
            if !logical(ax) || removed[i / 64] & (1 << (i % 64)) != 0 {
                continue;
            }
            if matches!(
                ax,
                K::HasKey(..)
                    | K::DlSafeRule(..)
                    | K::SameIndividual(..)
                    | K::DatatypeDefinition(..)
            ) {
                return Err(ScanStop::Over);
            }
            if matches!(ax, K::Declaration(Entity::NamedIndividual(n)) if private.contains(n.as_str()))
            {
                removed[i / 64] |= 1 << (i % 64);
            }
            let declaration = matches!(ax, K::Declaration(_));
            let tautology = matches!(ax, K::SubObjectPropertyOf(_, p) if top(p));
            crate::model::visit_axiom_structure(ax, &mut |e| {
                s.scan_step()?;
                if let Some(iri) = e.iri_str()
                    && (reserved(iri)
                        || (outer.contains(iri) && !matches!(e, EntityRef::ObjectProperty(_)))
                        || (!matches!(e, EntityRef::NamedIndividual(_)) && private.contains(iri)))
                {
                    return Err(ScanStop::Over);
                }
                match e {
                    EntityRef::AnonymousIndividual
                    | EntityRef::DataProperty(_)
                    | EntityRef::Datatype(_) => return Err(ScanStop::Over),
                    EntityRef::NamedIndividual(n)
                        if !declaration && private.contains(n.as_str()) =>
                    {
                        return Err(ScanStop::Over);
                    }
                    EntityRef::ObjectProperty(p) if !declaration => {
                        scratch.insert_set(&mut properties, p, s)?;
                        if (p.as_str() == vocab::OWL_TOP_OBJECT_PROPERTY && !tautology)
                            || outer.contains(p.as_str())
                        {
                            return Err(ScanStop::Over);
                        }
                    }
                    EntityRef::Class(c) => {
                        missing.remove(c);
                    }
                    _ => {}
                }
                Ok(())
            })?;
        }
        let mut declarations = Vec::new();
        for &c in &missing {
            s.scan_step()?;
            s.grow(c.as_str().len())?;
            s.push(&mut declarations, K::Declaration(Entity::Class(c.clone())))?;
        }
        dl_rules::sort_polled(&mut declarations, &mut |_| s.scan_step())?;
        let mut roles = Vec::new();
        for &p in &properties {
            s.scan_step()?;
            s.grow(p.as_str().len())?;
            s.push(&mut roles, p.clone())?;
        }
        dl_rules::sort_polled(&mut roles, &mut |_| s.scan_step())?;
        if trial.retry && tuples.len() > RETRY_ROWS {
            return Err(ScanStop::Over);
        }
        let group_ranks = sources.rank(&mut scratch, s)?;
        let pair_ranks = inner.rank(&mut scratch, s)?;
        for (group, pair, _) in &mut tuples {
            s.scan_step()?;
            *group = group_ranks[*group as usize];
            *pair = pair_ranks[*pair as usize];
        }
        dl_rules::sort_polled(&mut tuples, &mut |_| s.scan_step())?;
        let mut groups = Vec::new();
        let mut requirements = Vec::new();
        s.reserve(&mut requirements, tuples.len())?;
        // Retry restores pairs to K and gives every other requirement
        // its own witness. The original isolation check still covers all.
        if trial.retry {
            subjects.clear();
        }
        let mut from = 0;
        while from < tuples.len() {
            s.scan_step()?;
            let group = tuples[from].0;
            let mut end = from + 1;
            while end < tuples.len() && group == tuples[end].0 {
                s.scan_step()?;
                end += 1;
            }
            if !trial.retry || end - from != 2 {
                for &(_, pair, subject) in &tuples[from..end] {
                    s.scan_step()?;
                    requirements.push(pair);
                    if trial.retry {
                        subjects.push(subject);
                        s.push(
                            &mut groups,
                            (sources.keys[group as usize].1, requirements.len()),
                        )?;
                    }
                }
                if !trial.retry {
                    s.push(
                        &mut groups,
                        (sources.keys[group as usize].1, requirements.len()),
                    )?;
                }
            }
            from = end;
        }
        if requirements.is_empty()
            || (!trial.retry && groups.len() == requirements.len())
            || groups.len() > u32::MAX as usize
        {
            return Err(ScanStop::Over);
        }
        if trial.retry {
            settlement::sort_unique(&mut subjects, s)?;
            for (i, &ax) in rows.iter().enumerate() {
                s.scan_step()?;
                if let K::ClassAssertion(_, Individual::Named(n))
                | K::Declaration(Entity::NamedIndividual(n)) = ax
                    && subjects.binary_search(&n).is_err()
                {
                    removed[i / 64] &= !(1 << (i % 64));
                }
            }
        }
        scratch.bytes -= vec_bytes(&inner.keys);
        Ok(Self {
            requirements,
            groups: groups.len(),
            sources: groups,
            inner: inner.keys,
            removed,
            subjects,
            roles,
            declarations,
            retry: trial.retry,
        })
    }

    pub(super) fn repeats(&self) -> bool {
        !self.retry && self.inner.len() < self.requirements.len()
    }

    pub(super) fn can_retry(&self) -> bool {
        !self.retry && self.requirements.len() <= RETRY_ROWS
    }

    pub(super) fn removes(&self, i: usize) -> bool {
        self.removed[i / 64] & (1 << (i % 64)) != 0
    }

    // The planning scans read the expressions of class assertions, never
    // their subjects. Give them the full sequence, borrowing one restriction
    // per pair. Only expand() may supply these assertions to a component.
    pub(super) fn templates(
        &self,
        start: usize,
        s: &Scratch<'_>,
    ) -> Result<Templates<'_>, ScanStop> {
        let mut sources = Vec::new();
        let mut inner = Vec::new();
        s.reserve(&mut sources, self.sources.len())?;
        s.reserve(&mut inner, self.inner.len())?;
        for (i, &(source, _)) in self.sources.iter().enumerate() {
            s.scan_step()?;
            s.grow(u32::MAX.ilog10() as usize + 1 + source.as_str().len())?;
            sources.push(K::ClassAssertion(
                C::Class(source.clone()),
                Individual::anonymous((i + 1).to_string()),
            ));
        }
        for &(role, goal) in &self.inner {
            s.scan_step()?;
            s.grow(size_of::<C>() + role.as_str().len() + goal.as_str().len())?;
            inner.push(K::ClassAssertion(
                C::ObjectSomeValuesFrom(Property(role.clone()), Box::new(C::Class(goal.clone()))),
                Individual::anonymous(String::new()),
            ));
        }
        Ok(Templates {
            start,
            sources,
            inner,
            plan: self,
        })
    }

    pub(super) fn witnesses(&self, s: &Scratch<'_>) -> Result<Vec<K>, ScanStop> {
        let mut out = Vec::new();
        let n = self
            .groups
            .checked_add(self.requirements.len())
            .ok_or(ScanStop::Over)?;
        const LABEL: usize = u32::MAX.ilog10() as usize + 1;
        s.reserve(&mut out, n)?;
        let mut tmp = Held::new(s.meter);
        tmp.grow(LABEL, s)?;
        let mut from = 0;
        for (i, &(source, end)) in self.sources.iter().enumerate() {
            s.scan_step()?;
            s.grow(LABEL + source.as_str().len())?;
            let witness = Individual::anonymous((i + 1).to_string());
            out.push(K::ClassAssertion(C::Class(source.clone()), witness.clone()));
            for &pair in &self.requirements[from..end] {
                s.scan_step()?;
                let (inner, goal) = self.inner[pair as usize];
                s.grow(LABEL + size_of::<C>() + inner.as_str().len() + goal.as_str().len())?;
                out.push(K::ClassAssertion(
                    C::ObjectSomeValuesFrom(
                        Property(inner.clone()),
                        Box::new(C::Class(goal.clone())),
                    ),
                    witness.clone(),
                ));
            }
            from = end;
        }
        Ok(out)
    }
}

/// Unchanged assertions borrowed by the marked bound. Record their charge
/// during expansion so a pick can release it without walking them again.
#[derive(Default)]
pub(super) struct Assertions {
    rows: Vec<K>,
    heap: usize,
}

impl Assertions {
    pub(super) fn bytes(&self) -> usize {
        self.heap.saturating_add(vec_bytes(&self.rows))
    }
}

pub(super) struct Templates<'a> {
    pub(super) start: usize,
    sources: Vec<K>,
    inner: Vec<K>,
    plan: &'a Plan<'a>,
}

impl Templates<'_> {
    pub(super) fn len(&self) -> usize {
        self.sources.len() + self.plan.requirements.len()
    }

    pub(super) fn append<'a>(
        &'a self,
        held: &mut Vec<&'a K>,
        names: &mut Vec<&'a Individual>,
        s: &Scratch<'_>,
    ) -> Result<(), ScanStop> {
        let mut from = 0;
        for (i, &(_, end)) in self.plan.sources.iter().enumerate() {
            s.scan_step()?;
            let K::ClassAssertion(_, name) = &self.sources[i] else {
                unreachable!()
            };
            names.push(name);
            held.push(&self.sources[i]);
            for &pair in &self.plan.requirements[from..end] {
                s.scan_step()?;
                held.push(&self.inner[pair as usize]);
            }
            from = end;
        }
        Ok(())
    }

    /// A positive assertion has no holder. Its rewrite depends on this
    /// mark configuration and the inner pair alone. Recompute on every
    /// alternate and materialize just the final expression per witness.
    pub(super) fn expand<'a>(
        &'a self,
        storage: &'a mut Assertions,
        slots: &split::Slots,
        plain: &split::Plain<'_>,
        alt: Option<&split::RootAlt>,
        s: &Scratch<'_>,
    ) -> Result<Option<split::Marked<'a>>, Error> {
        let mut tmp = Held::new(s.meter);
        let mut marked = Vec::new();
        tmp.reserve_vec(&mut marked, self.inner.len(), s)?;
        for ax in &self.inner {
            if !s.spend(1)? {
                return Ok(None);
            }
            let before = s.meter.mark();
            let Some(mut row) = split::marked_inputs(&[ax], &[], slots, plain, alt, s)? else {
                return Ok(None);
            };
            let changed = row.owned.pop();
            tmp.bytes += s.meter.mark() - before;
            let buffers = vec_bytes(&row.kept) + vec_bytes(&row.owned);
            drop(row);
            tmp.release(buffers);
            marked.push(changed);
        }
        let mut owned = Vec::new();
        let mut kept = Vec::new();
        let mut changed = 0;
        for &pair in &self.plan.requirements {
            if !s.spend(1)? {
                return Ok(None);
            }
            changed += usize::from(marked[pair as usize].is_some());
        }
        s.reserve(&mut owned, changed)?;
        s.reserve(&mut storage.rows, self.plan.requirements.len() - changed)?;
        s.reserve(&mut kept, self.len() - changed)?;
        let mut from = 0;
        for (i, &(_, end)) in self.plan.sources.iter().enumerate() {
            if !s.spend(1)? {
                return Ok(None);
            }
            let K::ClassAssertion(_, name) = &self.sources[i] else {
                unreachable!()
            };
            for &pair in &self.plan.requirements[from..end] {
                if !s.spend(1)? {
                    return Ok(None);
                }
                let j = pair as usize;
                let template = marked[j].as_ref().unwrap_or(&self.inner[j]);
                let K::ClassAssertion(expr, _) = template else {
                    return Ok(None);
                };
                let bytes =
                    dl_reduce::axiom_retained_heap_bytes(template).saturating_add(match name {
                        Individual::Anonymous(label) => label.label().len(),
                        Individual::Named(_) => unreachable!(),
                    });
                s.grow(bytes)?;
                let dest = if marked[j].is_some() {
                    &mut owned
                } else {
                    storage.heap = storage.heap.saturating_add(bytes);
                    &mut storage.rows
                };
                dest.push(K::ClassAssertion(expr.clone(), name.clone()));
            }
            from = end;
        }
        let mut unchanged = storage.rows.iter();
        from = 0;
        for (i, &(_, end)) in self.plan.sources.iter().enumerate() {
            if !s.spend(1)? {
                return Ok(None);
            }
            kept.push(&self.sources[i]);
            for &pair in &self.plan.requirements[from..end] {
                if !s.spend(1)? {
                    return Ok(None);
                }
                if marked[pair as usize].is_none() {
                    kept.push(unchanged.next().unwrap());
                }
            }
            from = end;
        }
        Ok(Some(split::Marked { kept, owned }))
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{classify as cold, lines, ontology};
    use super::*;
    use std::sync::Arc;

    const PAIR: &str = "
        ClassAssertion(ObjectSomeValuesFrom(:p ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r :G))) :a)
        ClassAssertion(ObjectSomeValuesFrom(:p ObjectIntersectionOf(ObjectSomeValuesFrom(:r :H) :A)) :z)";
    const CORE: &str = "
        Declaration(NamedIndividual(:a)) Declaration(NamedIndividual(:middle))
        Declaration(ObjectProperty(:p)) SubObjectPropertyOf(:s :t)
        EquivalentClasses(owl:Thing :All) SubClassOf(:All :Everyone)
        ClassAssertion(:B :m) SubClassOf(:B :C) DifferentIndividuals(:m :n)
        ClassAssertion(:C :n) FunctionalObjectProperty(:s)";

    fn run(rows: &[&K], limits: &Limits) -> Result<Option<(Taxonomy, Saturation, Effort)>, Error> {
        let mut sat = Saturation::new();
        let mut effort = Effort::default();
        let bounded = certified::private_limits(limits);
        let session = Session {
            limits: &bounded,
            admitted: &Arc::new(AtomicUsize::new(0)),
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let Some((ok, tax, _)) = classify(&mut sat, rows, &session, &mut effort)? else {
            assert!(sat.split_answer.is_none());
            return Ok(None);
        };
        assert!(ok && sat.split_answer.is_some());
        assert!(session.peak.get() <= bounded.max_memory.unwrap());
        Ok(Some((tax, sat, effort)))
    }

    fn roles(sat: &Saturation) -> BTreeSet<(String, bool, BTreeSet<String>)> {
        let mut out = BTreeSet::new();
        assert_eq!(
            sat.visit_property_hierarchy(true, &mut |p, empty, supers| {
                out.insert((p.to_owned(), empty, supers.map(str::to_owned).collect()));
                true
            }),
            Some(true)
        );
        out
    }

    fn compare(body: &str) -> Effort {
        let ax = ontology(body);
        let mut rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
        let (reference, whole) = cold(&rows, &Limits::default());
        assert!(reference.complete && reference.consistent);
        let mut last = None;
        for (horn_memory, expansion) in [
            (None, Expansion::Eager),
            (Some(2 << 30), Expansion::Cautious),
        ] {
            rows.reverse();
            let (tax, sat, effort) = run(
                &rows,
                &Limits {
                    horn_memory,
                    expansion,
                    ..Limits::default()
                },
            )
            .unwrap()
            .expect("private certificate");
            assert_eq!(lines(&tax), lines(&reference.taxonomy));
            assert_eq!(sat.realization(), whole.realization());
            assert_eq!(roles(&sat), roles(&whole));
            for n in tax.nodes() {
                for c in &n.classes {
                    assert_eq!(sat.describe(c), whole.describe(c));
                }
            }
            last = Some(effort);
        }
        last.unwrap()
    }

    #[test]
    fn shared_restrictions_keep_lexical_group_order_and_witness_marks() {
        let body = format!("{PAIR}
            ClassAssertion(ObjectSomeValuesFrom(:p ObjectIntersectionOf(:B ObjectSomeValuesFrom(:r :G))) :b)
            ClassAssertion(ObjectSomeValuesFrom(:p ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r :G))) :c)
            Declaration(NamedIndividual(:b))");
        let input = ontology(&body);
        let rows: Vec<_> = input.iter().rev().map(|ax| &ax.kind).collect();
        let limits = Limits::default();
        let s = Scratch {
            meter: &Meter::new(None),
            limits: &limits,
            work: Cell::new(0),
        };
        let plan = Plan::build(&rows, &Trial::default(), &s).unwrap();
        assert_eq!((plan.groups, plan.inner.len()), (2, 2));
        assert!((0..rows.len()).all(|i| plan.removes(i)));
        let full = plan.witnesses(&s).unwrap();
        let w = plan.templates(0, &s).unwrap();
        let mut held = Vec::with_capacity(w.len());
        let mut names = Vec::with_capacity(plan.groups);
        w.append(&mut held, &mut names, &s).unwrap();
        assert_eq!(
            names,
            [&Individual::anonymous("1"), &Individual::anonymous("2")]
        );
        let full_rows: Vec<_> = full.iter().collect();
        let unrelated = "SubClassOf(:X ObjectExactCardinality(2 :u :G))";
        for core in [
            "Declaration(Class(:G)) Declaration(Class(:H))",
            "SubClassOf(:X ObjectExactCardinality(2 :r :G))",
            unrelated,
        ] {
            let ax = ontology(core);
            let trigger: Vec<_> = ax.iter().map(|a| &a.kind).collect();
            let tax = cold(&trigger, &limits).0.taxonomy;
            let closed = closure(&tax, false, &s).unwrap().unwrap();
            let slots = split::slots(&trigger, &s).unwrap().unwrap();
            let plain = split::plain(
                &slots,
                &[],
                &held,
                held.len(),
                &trigger,
                &tax,
                &closed,
                &[],
                &[],
                &s,
            )
            .unwrap()
            .unwrap();
            let expected =
                split::marked(&full_rows, &[], &slots, &plain, None, &[], &[], &names, &s)
                    .unwrap()
                    .unwrap();
            let mut storage = Assertions::default();
            let before = s.meter.mark();
            let actual = split::marked_bound(
                &held,
                &[],
                &slots,
                &plain,
                None,
                &[],
                &[],
                &names,
                Some(&w),
                &mut storage,
                &s,
            )
            .unwrap()
            .unwrap();
            assert_eq!(actual.kept, expected.kept);
            assert_eq!(actual.owned, expected.owned);
            let marked_bytes =
                heap(&actual.owned) + vec_bytes(&actual.owned) + vec_bytes(&actual.kept);
            drop(actual);
            if core == unrelated {
                assert_eq!(storage.rows.len(), plan.requirements.len());
            }
            assert_eq!(storage.heap, heap(&storage.rows));
            s.meter.free(marked_bytes + storage.bytes());
            assert_eq!(s.meter.mark(), before);
        }
        compare(&body);
    }

    #[test]
    fn original_signature_top_aliases_retained_types_and_roles() {
        compare(PAIR);
        compare(&format!("{PAIR} {CORE}"));
    }

    #[test]
    fn direct_restrictions_are_required_even_when_nested_ones_hold() {
        let ax = ontology(&format!(
            "{PAIR}
            SubClassOf(:A ObjectAllValuesFrom(:r ObjectComplementOf(:G)))
            SubClassOf(:A ObjectSomeValuesFrom(:s ObjectSomeValuesFrom(:r :G)))"
        ));
        let rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
        assert!(run(&rows, &Limits::default()).unwrap().is_none());
        assert!(!cold(&rows, &Limits::default()).0.consistent);
    }

    #[test]
    fn keeps_enumerations_inequalities_and_their_individuals() {
        compare(&format!(
            "{PAIR}
            SubClassOf(:Holder ObjectExactCardinality(2 :u :Base))
            EquivalentClasses(:Status ObjectOneOf(:i :j :k))
            DifferentIndividuals(:i :j :k)
            ClassAssertion(:Tag :i) ClassAssertion(:Tag :j) ClassAssertion(:Tag :k)
            SubClassOf(:Item ObjectSomeValuesFrom(:hasStatus :Status))
            SubClassOf(ObjectSomeValuesFrom(:hasStatus :Tag) :Tagged)
            ClassAssertion(:Item :m)"
        ));
    }

    #[test]
    fn split_upper_and_original_settlement() {
        let effort = compare(&format!(
            "{PAIR} {CORE}
            SubClassOf(:X ObjectUnionOf(:Y :Z)) SubClassOf(:Y :V) SubClassOf(:Z :V)
            SubClassOf(:D ObjectExactCardinality(2 :u :E))"
        ));
        assert!(effort.split >= 1);
        assert!(effort.settled > 0 || effort.split > 1);
    }

    #[test]
    fn clashing_group_restores_original_pair_and_splits_larger_groups() {
        let effort = compare(&format!("{PAIR}
            FunctionalObjectProperty(:r) DisjointClasses(:G :H)
            ClassAssertion(ObjectSomeValuesFrom(:p ObjectIntersectionOf(:B ObjectSomeValuesFrom(:s :G))) :i)
            ClassAssertion(ObjectSomeValuesFrom(:p ObjectIntersectionOf(:B ObjectSomeValuesFrom(:s :H))) :j)
            ClassAssertion(ObjectSomeValuesFrom(:p ObjectIntersectionOf(:B ObjectSomeValuesFrom(:s :H))) :k)"));
        assert_eq!(effort.runs, 4);
    }

    #[test]
    fn isolation_failures_decline_before_any_solve() {
        for extra in [
            "ObjectPropertyDomain(:p :D)",
            "ObjectPropertyRange(:p :D)",
            "InverseObjectProperties(:p :q)",
            "SubObjectPropertyOf(ObjectPropertyChain(:p :q) :s)",
            "NegativeObjectPropertyAssertion(:p :i :j)",
            "HasKey(:B (:p) ())",
            "SubClassOf(:C ObjectOneOf(:a))",
            "SameIndividual(:a :i)",
            "DifferentIndividuals(:a :i)",
            "SubClassOf(:B ObjectSomeValuesFrom(ObjectInverseOf(:p) :A))",
            "ClassAssertion(:B :z)",
            "SubObjectPropertyOf(owl:topObjectProperty :s)",
            "ClassAssertion(ObjectSomeValuesFrom(:q ObjectIntersectionOf(:B ObjectSomeValuesFrom(:p :H))) :i)",
            "ClassAssertion(:B _:x)",
            "ClassAssertion(:B :p)",
        ] {
            let ax = ontology(&format!("{PAIR} {extra}"));
            let rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
            let s = Scratch {
                meter: &Meter::new(None),
                limits: &Limits::default(),
                work: Cell::new(0),
            };
            assert!(
                Plan::build(&rows, &Trial::default(), &s).is_err(),
                "{extra}"
            );
            assert!(run(&rows, &Limits::default()).unwrap().is_none(), "{extra}");
        }
    }

    #[test]
    fn inconsistent_core_or_impossible_witness_never_certifies() {
        for extra in [
            "SubClassOf(:G owl:Nothing)",
            "ClassAssertion(owl:Nothing :i)",
        ] {
            let ax = ontology(&format!("{PAIR} {extra}"));
            let rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
            assert!(run(&rows, &Limits::default()).unwrap().is_none());
            assert!(!cold(&rows, &Limits::default()).0.consistent);
        }
    }

    fn repeated() -> Vec<Axiom> {
        let mut body = CORE.to_string();
        for i in 0..MIN_ASSERTIONS {
            body.push_str(&format!(" ClassAssertion(ObjectSomeValuesFrom(:p ObjectIntersectionOf(:A ObjectSomeValuesFrom(:r :G))) :a{i})"));
        }
        ontology(&body)
    }

    #[test]
    fn incremental_edits_after_projection_do_not_retry_detachment() {
        let ax = repeated();
        let more = ontology("SubClassOf(:Extra :New)");
        let limits = Limits {
            bounds: true,
            ..Limits::default()
        };
        for add in [false, true] {
            let mut rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
            ATTEMPTS.set(0);
            let (_, mut sat) = cold(&rows, &limits);
            assert!(sat.projected);
            assert_eq!(ATTEMPTS.get(), 1);
            let before = rows.len();
            if add {
                rows.push(&more[0].kind);
            }
            let changes = Changes {
                added: &rows[before..],
                removed: &[],
            };
            let out = sat.classify(&rows, Some(changes), &limits).unwrap();
            assert_eq!(ATTEMPTS.get(), 1, "addition = {add}");
            let (fresh, whole) = cold(
                &rows,
                &Limits {
                    no_projection: true,
                    ..limits.clone()
                },
            );
            assert!(out.complete && out.consistent);
            assert_eq!(lines(&out.taxonomy), lines(&fresh.taxonomy));
            assert_eq!(sat.realization(), whole.realization());
            assert_eq!(roles(&sat), roles(&whole));
        }
    }

    #[test]
    fn routed_at_both_caps() {
        let ax = repeated();
        let rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
        let (reference, whole) = cold(
            &rows,
            &Limits {
                no_projection: true,
                ..Limits::default()
            },
        );
        for cap in [None, Some(2 << 30)] {
            let (out, sat) = cold(
                &rows,
                &Limits {
                    bounds: true,
                    horn_memory: cap,
                    ..Limits::default()
                },
            );
            assert!(out.complete && out.stats.bounds_certified && sat.split_answer.is_some());
            assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
            assert_eq!(sat.realization(), whole.realization());
        }
    }

    #[test]
    fn witness_marking_and_role_graph_admit_before_allocating() {
        const LONG: usize = 1 << 17;
        let body = PAIR.replace(":G", &format!(":G{}", "g".repeat(LONG)));
        let ax = ontology(&body);
        let rows: Vec<_> = ax.iter().map(|a| &a.kind).collect();
        let core = ontology(&format!(
            "SubClassOf(:X ObjectExactCardinality(2 :r :F{}))",
            "f".repeat(LONG)
        ));
        let trigger = [&core[0].kind];
        let mut rbox = String::new();
        for i in 0..512 {
            rbox.push_str(&format!(" SubObjectPropertyOf(:q{i} :q{})", i + 1));
        }
        let roles = ontology(&rbox);
        let base: Vec<_> = roles.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let setup = Scratch {
            meter: &Meter::new(None),
            limits: &limits,
            work: Cell::new(0),
        };
        let plan = Plan::build(&rows, &Trial::default(), &setup).ok().unwrap();
        let witnesses = plan.witnesses(&setup).ok().unwrap();
        let tax = cold(&trigger, &limits).0.taxonomy;
        let closed = closure(&tax, false, &setup).unwrap().unwrap();
        let slots = split::slots(&trigger, &setup).unwrap().unwrap();
        let make = |s: &Scratch<'_>| {
            split::plain(
                &slots,
                &[],
                &base,
                base.len(),
                &trigger,
                &tax,
                &closed,
                &[],
                &[],
                s,
            )
        };
        let plain = make(&setup).unwrap().unwrap();
        #[derive(Debug, Clone, Copy)]
        enum Stage {
            Slots,
            Plain,
            Inputs,
            Full,
        }
        for stage in [Stage::Slots, Stage::Plain, Stage::Inputs, Stage::Full] {
            let run = |stop| {
                let grants = Cell::new(0);
                let paid = Cell::new(0);
                let gate = |n| {
                    grants.set(grants.get() + 1);
                    if grants.get() == stop {
                        return false;
                    }
                    paid.set(n);
                    true
                };
                let meter = Meter::new(Some(&gate));
                let s = Scratch {
                    meter: &meter,
                    limits: &limits,
                    work: Cell::new(0),
                };
                let (result, sample) = measure_allocations(|| match stage {
                    Stage::Slots => split::slots(&trigger, &s)
                        .map(|v| v.map(|slots| assert!(!slots.is_empty()))),
                    Stage::Plain => make(&s).map(|v| v.map(drop)),
                    Stage::Inputs => {
                        split::marked_inputs(&[], &witnesses, &slots, &plain, None, &s)
                            .map(|v| v.map(|m| assert!(!m.owned.is_empty())))
                    }
                    Stage::Full => {
                        split::marked(&[], &witnesses, &slots, &plain, None, &[], &[], &[], &s)
                            .map(|v| v.map(|m| assert!(!m.owned.is_empty())))
                    }
                });
                assert!(
                    sample.peak <= paid.get(),
                    "stage={stage:?}, stop={stop}, {sample:?}, paid={}",
                    paid.get()
                );
                if stop == usize::MAX {
                    assert!(matches!(result, Ok(Some(()))));
                } else {
                    assert!(
                        matches!(result, Err(Error::Memory { .. })),
                        "stage={stage:?} stop={stop}"
                    );
                    assert_eq!(grants.get(), stop);
                    assert_eq!(meter.live(), 0);
                }
                grants.get()
            };
            let n = run(usize::MAX);
            assert!(n > 1);
            for stop in 1..=n {
                run(stop);
            }
        }
    }

    #[test]
    fn refuses_every_new_table_and_witness_grant_before_use() {
        let ax = repeated();
        let rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
        let limits = Limits::default();
        let probe = |stop: usize| {
            let grants = Cell::new(0);
            let accept = |_: usize| {
                grants.set(grants.get() + 1);
                grants.get() != stop
            };
            let meter = Meter::new(Some(&accept));
            let s = Scratch {
                meter: &meter,
                limits: &limits,
                work: Cell::new(0),
            };
            let result = (|| -> Result<(), ScanStop> {
                let plan = Plan::build(&rows, &Trial::default(), &s)?;
                let w = plan.witnesses(&s)?;
                assert_eq!(w.len(), MIN_ASSERTIONS + 1);
                Ok(())
            })();
            if stop == usize::MAX {
                assert!(result.is_ok());
            } else {
                assert!(matches!(
                    result,
                    Err(ScanStop::Caller(Error::Memory { .. }))
                ));
                assert_eq!(grants.get(), stop);
            }
            grants.get()
        };
        let grants = probe(usize::MAX);
        assert!(grants > 10);
        for stop in 1..=grants {
            probe(stop);
        }
        let denied = Meter::new(Some(&|_| false));
        let s = Scratch {
            meter: &denied,
            limits: &limits,
            work: Cell::new(0),
        };
        let mut pairs = [1u64];
        let name = NamedIndividual::new("urn:x");
        assert!(matches!(
            publish::restore(&[], &[&name], &mut pairs, &s),
            Err(Error::Memory { .. })
        ));
        assert_eq!(denied.live(), 0);
        assert_eq!(pairs, [1]);
        assert!(matches!(
            run(
                &rows,
                &Limits {
                    horn_memory: Some(1),
                    ..Limits::default()
                }
            ),
            Err(Error::Memory { .. })
        ));
        assert!(run(&rows, &limits).unwrap().is_some());
    }

    // Expire the synthetic deadline one poll before the expected stop.
    fn stop_in(phase: WalkPhase, timeout: bool, after: usize) -> (Limits, Arc<AtomicUsize>) {
        WALK_PHASE.set(None);
        let deadline = Arc::new(admission_test::TestDeadline::future());
        let seen = Arc::new(AtomicUsize::new(0));
        let polls = seen.clone();
        let limits = Limits {
            deadline: timeout.then(|| deadline.instant()),
            cancelled: Some(Arc::new(move || {
                if WALK_PHASE.get() == Some(phase) && polls.fetch_add(1, Ordering::Relaxed) == after
                {
                    if !timeout {
                        return true;
                    }
                    deadline.expire();
                }
                false
            })),
            ..Limits::default()
        };
        (limits, seen)
    }

    fn assert_walk_stops(phase: WalkPhase, mut run: impl FnMut(&Scratch<'_>) -> Result<(), Error>) {
        for timeout in [false, true] {
            let (limits, seen) = stop_in(phase, timeout, 2);
            let meter = Meter::new(None);
            let s = Scratch {
                meter: &meter,
                limits: &limits,
                work: Cell::new(0),
            };
            let result = run(&s);
            assert!(
                matches!(
                    (timeout, result),
                    (true, Err(Error::Timeout)) | (false, Err(Error::Cancelled))
                ),
                "{phase:?}"
            );
            assert_eq!(seen.load(Ordering::Relaxed), 3);
            assert_eq!(meter.live(), 0);
        }
        WALK_PHASE.set(None);
    }

    #[test]
    fn isolation_scan_polls_across_private_witnesses() {
        let ax = repeated();
        let rows: Vec<_> = ax.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let setup = Scratch {
            meter: &Meter::new(None),
            limits: &limits,
            work: Cell::new(0),
        };
        let plan = Plan::build(&rows, &Trial::default(), &setup).unwrap();
        let witnesses = plan.witnesses(&setup).unwrap();
        let base: Vec<_> = witnesses.iter().cycle().take(8192).collect();
        let ax = ontology("SubClassOf(:Hub ObjectUnionOf(:L :R))");
        let trigger = [&ax[0].kind];
        let tax = cold(&trigger, &limits).0.taxonomy;
        let closed = closure(&tax, false, &setup).unwrap().unwrap();
        let heads = split::heads(&trigger, true, true, &setup).unwrap().unwrap();
        let slots = split::Slots::default();
        assert_walk_stops(WalkPhase::Isolation, |s| {
            split::plain(
                &slots,
                &heads,
                &base,
                base.len(),
                &trigger,
                &tax,
                &closed,
                &[],
                &[],
                s,
            )
            .map(drop)
        });
    }

    #[test]
    fn role_graph_polls_while_draining_leaf_vertices() {
        let core = ontology("SubClassOf(:X ObjectExactCardinality(2 :r :F))");
        let trigger = [&core[0].kind];
        let limits = Limits::default();
        let setup = Scratch {
            meter: &Meter::new(None),
            limits: &limits,
            work: Cell::new(0),
        };
        let tax = cold(&trigger, &limits).0.taxonomy;
        let closed = closure(&tax, false, &setup).unwrap().unwrap();
        let slots = split::slots(&trigger, &setup).unwrap().unwrap();
        for phase in [WalkPhase::SubLeaves, WalkPhase::SupLeaves] {
            let mut rbox = String::new();
            for i in 0..8192 {
                if phase == WalkPhase::SubLeaves {
                    rbox.push_str(&format!(" SubObjectPropertyOf(:q{i} :r)"));
                } else {
                    rbox.push_str(&format!(" SubObjectPropertyOf(:r :q{i})"));
                }
            }
            let roles = ontology(&rbox);
            let base: Vec<_> = roles.iter().map(|a| &a.kind).collect();
            assert_walk_stops(phase, |s| {
                split::plain(
                    &slots,
                    &[],
                    &base,
                    base.len(),
                    &trigger,
                    &tax,
                    &closed,
                    &[],
                    &[],
                    s,
                )
                .map(drop)
            });
        }
    }

    #[test]
    fn reverse_world_membership_polls_inside_a_single_row() {
        let mut body =
            String::from("Declaration(Class(:A)) Declaration(Class(:B)) ClassAssertion(:T :m)");
        for i in 0..1024 {
            body.push_str(&format!(" Declaration(Class(:F{i}))"));
        }
        let ax = ontology(&body);
        let rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
        let (out, mut sat) = cold(&rows, &Limits::default());
        let a = sat.met_class_ex("urn:bounds:A").unwrap();
        let b = sat.met_class_ex("urn:bounds:B").unwrap();
        let mut wide: Vec<_> = sat.interner.met_classes().filter(|&e| e != a).collect();
        assert!(wide.len() >= 1024);
        wide.push(a);
        sat.worlds.insert(a, (true, vec![b]));
        sat.worlds.insert(b, (false, wide));
        let name = NamedIndividual::new("urn:bounds:m");
        assert_walk_stops(WalkPhase::ReverseWorld, |s| {
            types(&sat, &out.taxonomy, &[&name], false, s).map(drop)
        });
    }

    #[test]
    fn retained_types_meter_and_poll_both_closures() {
        let mut body = String::from("ClassAssertion(:T :m)");
        for i in 0..256 {
            body.push_str(&format!(
                " SubClassOf(:B{i} owl:Nothing) SubClassOf(owl:Thing :U{i})"
            ));
        }
        let ax = ontology(&body);
        let rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
        let limits = Limits::default();
        let (out, mut sat) = cold(&rows, &limits);
        sat.clear_query_cache();
        sat.query_budget = query::QueryBudget::disabled();
        let name = NamedIndividual::new("urn:bounds:m");
        let extract = |meter: &Meter<'_>, limits: &Limits| {
            let s = Scratch {
                meter,
                limits,
                work: Cell::new(0),
            };
            types(&sat, &out.taxonomy, &[&name], false, &s)
        };
        for phase in [WalkPhase::Bottom, WalkPhase::Top] {
            WALK_PHASE.set(None);
            let paid = Cell::new(0);
            let gate = |n| {
                if WALK_PHASE.get() == Some(phase) {
                    return false;
                }
                paid.set(n);
                true
            };
            let meter = Meter::new(Some(&gate));
            let (result, sample) = measure_allocations(|| extract(&meter, &limits));
            assert!(matches!(result, Err(Error::Memory { .. })), "{phase:?}");
            assert!(sample.peak <= paid.get(), "{sample:?}, paid={}", paid.get());
            assert_eq!(meter.live(), 0);
            for timeout in [false, true] {
                let (limits, seen) = stop_in(phase, timeout, 2);
                let meter = Meter::new(None);
                let result = extract(&meter, &limits);
                assert!(matches!(
                    (timeout, result),
                    (true, Err(Error::Timeout)) | (false, Err(Error::Cancelled))
                ));
                assert_eq!(seen.load(Ordering::Relaxed), 3);
                assert_eq!(meter.live(), 0);
            }
        }
        WALK_PHASE.set(None);
        assert!(extract(&Meter::new(None), &limits).unwrap().is_some());
    }

    #[test]
    fn publication_stops_before_replacing_the_caller() {
        let ax = ontology("SubClassOf(:T :U) ClassAssertion(:T :m)");
        let rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
        let (out, low) = cold(&rows, &Limits::default());
        let names: Vec<_> = (0..2048)
            .map(|i| NamedIndividual::new(format!("urn:test:{i:04}")))
            .collect();
        let names: Vec<_> = names.iter().collect();
        let settlement = publish::Settlement {
            low: &out.taxonomy,
            names: &names,
            types: &[],
            proved: &[],
        };
        for (phase, after) in [
            (WalkPhase::Ownership, 0),
            (WalkPhase::Ownership, 10),
            (WalkPhase::Commit, 0),
        ] {
            for timeout in [false, true] {
                let (limits, seen) = stop_in(phase, timeout, after);
                let session = Session {
                    limits: &limits,
                    admitted: &Arc::new(AtomicUsize::new(0)),
                    held: 0,
                    peak: Cell::new(0),
                    defer: Cell::new(false),
                };
                let meter = Meter::new(None);
                let s = Scratch {
                    meter: &meter,
                    limits: &limits,
                    work: Cell::new(0),
                };
                let mut sat = Saturation::new();
                sat.dirty = true;
                let roles = publish::capture(&low, &[], &s).unwrap();
                let result =
                    settlement.publish(&mut sat, roles, &rows, &session, 0, Instant::now(), &s);
                assert!(
                    matches!(
                        (timeout, result),
                        (true, Err(Error::Timeout)) | (false, Err(Error::Cancelled))
                    ),
                    "{phase:?}"
                );
                assert_eq!(seen.load(Ordering::Relaxed), after + 1);
                assert!(sat.dirty && !sat.projected && sat.split_answer.is_none());
                assert_eq!(meter.live(), 0);
            }
        }
        WALK_PHASE.set(None);
    }

    #[test]
    fn stop_inside_scan_and_restoration() {
        let ax = repeated();
        let rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
        let polls = Arc::new(AtomicUsize::new(0));
        let counter = polls.clone();
        let cancel = Limits {
            cancelled: Some(Arc::new(move || {
                counter.fetch_add(1, Ordering::Relaxed) == 10
            })),
            ..Limits::default()
        };
        assert!(matches!(run(&rows, &cancel), Err(Error::Cancelled)));
        assert_eq!(polls.load(Ordering::Relaxed), 11);
        let expired = Limits {
            deadline: Some(Instant::now()),
            ..Limits::default()
        };
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &expired,
            work: Cell::new(31),
        };
        assert!(matches!(
            Plan::build(&rows, &Trial::default(), &s),
            Err(ScanStop::Caller(Error::Timeout))
        ));
        let name = NamedIndividual::new("urn:test");
        s.work.set(RANGE_POLL_STEP - 2);
        assert!(matches!(
            publish::restore(&[], &[&name, &name], &mut [], &s),
            Err(Error::Timeout)
        ));
        let s = Scratch {
            meter: &meter,
            limits: &Limits::default(),
            work: Cell::new(ROW_WORK),
        };
        assert!(matches!(
            Plan::build(&rows, &Trial::default(), &s),
            Err(ScanStop::Over)
        ));
    }

    #[test]
    fn pool_refusal_recovers_on_original_input() {
        let ax = repeated();
        let rows: Vec<_> = ax.iter().map(|k| &k.kind).collect();
        let grants = Arc::new(AtomicUsize::new(0));
        let counter = grants.clone();
        let limits = Limits {
            bounds: true,
            charge: Some(Arc::new(move |_| {
                counter.fetch_add(1, Ordering::Relaxed) != 1
            })),
            ..Limits::default()
        };
        let (reference, full) = cold(
            &rows,
            &Limits {
                no_projection: true,
                ..Limits::default()
            },
        );
        let (out, sat) = cold(&rows, &limits);
        assert!(grants.load(Ordering::Relaxed) > 2);
        assert!(out.complete);
        assert_eq!(lines(&out.taxonomy), lines(&reference.taxonomy));
        assert_eq!(sat.realization(), full.realization());
    }

    #[test]
    fn mixed_union_existential_scan_admits_and_polls_across_private_witnesses() {
        let ax = repeated();
        let rows: Vec<_> = ax.iter().map(|a| &a.kind).collect();
        let limits = Limits::default();
        let setup = Scratch {
            meter: &Meter::new(None),
            limits: &limits,
            work: Cell::new(0),
        };
        let plan = Plan::build(&rows, &Trial::default(), &setup).unwrap();
        let witnesses = plan.witnesses(&setup).unwrap();
        let mut extra = String::new();
        for i in 0..64 {
            extra.push_str(&format!(
                " SubClassOf(:Hub{i} ObjectUnionOf(:L ObjectSomeValuesFrom(:r :G)))"
            ));
        }
        for i in 0..128 {
            extra.push_str(&format!(" SubClassOf(:H{i} ObjectSomeValuesFrom(:r :G))"));
        }
        let mixed = ontology(&extra);
        let triggers: Vec<_> = mixed[..64].iter().map(|a| &a.kind).collect();
        let holders: Vec<_> = mixed[64..].iter().map(|a| &a.kind).collect();
        let mut tax_rows = triggers.clone();
        tax_rows.extend_from_slice(&holders);
        let tax = cold(&tax_rows, &limits).0.taxonomy;
        let closed = closure(&tax, false, &setup).unwrap().unwrap();
        let heads = split::heads(&triggers, true, true, &setup)
            .unwrap()
            .unwrap();
        let slots = split::Slots::default();
        let mut base: Vec<_> = witnesses.iter().cycle().take(8192).collect();
        base.extend_from_slice(&holders);

        // Cancellation and deadline must stop specifically inside the mixed-union
        // held-row scan over private witnesses.
        assert_walk_stops(WalkPhase::MixedUnion, |s| {
            split::plain(
                &slots,
                &heads,
                &base,
                base.len(),
                &triggers,
                &tax,
                &closed,
                &[],
                &[],
                s,
            )
            .map(drop)
        });

        // Memory refusal specifically inside the mixed-union held-row scan must
        // refuse after entering the phase and release all scratch credit.
        WALK_PHASE.set(None);
        let mixed_grants = Arc::new(AtomicUsize::new(0));
        let seen_grants = mixed_grants.clone();
        let gate = move |_: usize| {
            if WALK_PHASE.get() == Some(WalkPhase::MixedUnion) {
                seen_grants.fetch_add(1, Ordering::Relaxed) < 1
            } else {
                true
            }
        };
        let tight = Meter::new(Some(&gate));
        let tight_s = Scratch {
            meter: &tight,
            limits: &limits,
            work: Cell::new(0),
        };
        assert!(matches!(
            split::plain(
                &slots,
                &heads,
                &base,
                base.len(),
                &triggers,
                &tax,
                &closed,
                &[],
                &[],
                &tight_s,
            ),
            Err(Error::Memory { .. })
        ));
        assert_eq!(mixed_grants.load(Ordering::Relaxed), 2);
        assert_eq!(tight.live(), 0);
        WALK_PHASE.set(None);
    }
}
