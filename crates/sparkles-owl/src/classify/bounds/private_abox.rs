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

pub(super) struct Plan<'a> {
    requirements: Vec<Requirement<'a>>,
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
        let mut requirements = Vec::new();
        let mut outer = FxHashSet::default();
        let mut missing = FxHashSet::default();
        let mut properties = FxHashSet::default();
        for &ax in rows {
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
                scratch.insert_set(&mut missing, q.source, s)?;
                scratch.insert_set(&mut missing, q.goal, s)?;
                if !scratch.insert_set(&mut private, q.subject.as_str(), s)? {
                    return Err(ScanStop::Over);
                }
                s.push(&mut subjects, q.subject)?;
                s.push(&mut requirements, q)?;
            }
        }
        settlement::sort_unique(&mut subjects, s)?;
        if subjects.len() != requirements.len() || subjects.is_empty() {
            return Err(ScanStop::Over);
        }
        // No anonymous input or reserved names: anonymous labels generated
        // below are fresh even in the normalizer's internal name space.
        for &ax in rows {
            s.scan_step()?;
            if !logical(ax) {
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
            let candidate = requirement(ax);
            let declaration = matches!(ax, K::Declaration(_));
            let tautology = matches!(ax, K::SubObjectPropertyOf(_, p) if top(p));
            crate::model::visit_axiom_structure(ax, &mut |e| {
                s.scan_step()?;
                if let Some(iri) = e.iri_str()
                    && (iri.starts_with(dl_reduce::PREFIX)
                        || guarded::ours(iri)
                        || iri.starts_with(index::ANONYMOUS)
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
                        if !declaration && candidate.is_none() && private.contains(n.as_str()) =>
                    {
                        return Err(ScanStop::Over);
                    }
                    EntityRef::ObjectProperty(p) if !declaration => {
                        scratch.insert_set(&mut properties, p, s)?;
                        if (p.as_str() == vocab::OWL_TOP_OBJECT_PROPERTY && !tautology)
                            || (outer.contains(p.as_str())
                                && candidate.is_none_or(|q| q.outer != p || q.inner == p))
                        {
                            return Err(ScanStop::Over);
                        }
                    }
                    EntityRef::Class(c) if candidate.is_none() => {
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
        dl_rules::sort_polled(&mut requirements, &mut |_| s.scan_step())?;
        let mut groups = 0;
        let mut kept = 0;
        let mut from = 0;
        // A global clash does not identify a bad group. On one bounded
        // rebuild, restore pairs to K and split larger groups into single
        // witnesses. Recheck the entire new W before using any answer.
        if trial.retry && requirements.len() > RETRY_ROWS {
            return Err(ScanStop::Over);
        }
        while from < requirements.len() {
            s.scan_step()?;
            let first = requirements[from];
            let mut end = from + 1;
            while end < requirements.len() && first.same_group(requirements[end]) {
                s.scan_step()?;
                end += 1;
            }
            if !trial.retry || end - from != 2 {
                groups += if trial.retry { end - from } else { 1 };
                for i in from..end {
                    s.scan_step()?;
                    requirements[kept] = requirements[i];
                    kept += 1;
                }
            }
            from = end;
        }
        if kept == 0 || (!trial.retry && groups == kept) || groups > u32::MAX as usize {
            return Err(ScanStop::Over);
        }
        requirements.truncate(kept);
        if trial.retry {
            subjects.clear();
            for q in &requirements {
                s.scan_step()?;
                subjects.push(q.subject);
            }
            settlement::sort_unique(&mut subjects, s)?;
        }
        Ok(Self {
            requirements,
            subjects,
            roles,
            declarations,
            groups,
            retry: trial.retry,
        })
    }

    pub(super) fn can_retry(&self) -> bool {
        !self.retry && self.requirements.len() <= RETRY_ROWS
    }

    pub(super) fn removes(&self, k: &K) -> bool {
        match k {
            K::ClassAssertion(_, Individual::Named(n))
            | K::Declaration(Entity::NamedIndividual(n)) => self.subjects.binary_search(&n).is_ok(),
            _ => false,
        }
    }

    // Eliminate the private Q by asserting its direct consequences on
    // the same fresh anonymous witness. No synthetic taxonomy IDs exist.
    pub(super) fn witnesses(&self, s: &Scratch<'_>) -> Result<Vec<K>, ScanStop> {
        let mut out = Vec::new();
        let n = self
            .groups
            .checked_add(self.requirements.len())
            .ok_or(ScanStop::Over)?;
        const LABEL: usize = u32::MAX.ilog10() as usize + 1;
        s.reserve(&mut out, n)?;
        let mut prev = None;
        let mut group = 0u32;
        for &q in &self.requirements {
            s.scan_step()?;
            if self.retry || prev.is_none_or(|p| !q.same_group(p)) {
                group += 1;
                s.grow(LABEL)?;
                s.grow(q.source.as_str().len())?;
                out.push(K::ClassAssertion(
                    C::Class(q.source.clone()),
                    Individual::anonymous(group.to_string()),
                ));
            }
            prev = Some(q);
            s.grow(LABEL + size_of::<C>())?;
            s.grow(q.inner.as_str().len())?;
            s.grow(q.goal.as_str().len())?;
            out.push(K::ClassAssertion(
                C::ObjectSomeValuesFrom(
                    Property(q.inner.clone()),
                    Box::new(C::Class(q.goal.clone())),
                ),
                Individual::anonymous(group.to_string()),
            ));
        }
        if out.len() != n || group as usize != self.groups {
            return Err(ScanStop::Over);
        }
        Ok(out)
    }
}

impl Requirement<'_> {
    fn same_group(self, other: Self) -> bool {
        self.outer == other.outer && self.source == other.source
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

        // Cancellation and deadline must stop inside the mixed-union scan over held witnesses.
        let polls = Arc::new(AtomicUsize::new(0));
        let seen = polls.clone();
        let cancel = Limits {
            cancelled: Some(Arc::new(move || seen.fetch_add(1, Ordering::Relaxed) >= 4)),
            ..Limits::default()
        };
        let meter = Meter::new(None);
        let cancel_s = Scratch {
            meter: &meter,
            limits: &cancel,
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
                &cancel_s,
            ),
            Err(Error::Cancelled)
        ));
        assert!(polls.load(Ordering::Relaxed) >= 5);
        assert_eq!(meter.mark(), 0);

        let expired = Limits {
            deadline: Some(std::time::Instant::now() - std::time::Duration::from_secs(1)),
            ..Limits::default()
        };
        let dead_s = Scratch {
            meter: &meter,
            limits: &expired,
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
                &dead_s,
            ),
            Err(Error::Timeout)
        ));
        assert_eq!(meter.mark(), 0);

        // Tight memory refusal during mixed-union target/holder collection must refuse cleanly
        // and release all scratch credit.
        let gate = |bytes: usize| bytes <= 1024;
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
        assert_eq!(tight.mark(), 0);
    }
}
