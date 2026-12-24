//! Isolated unary assertions over a terminology closed under disjoint union.
//! Add a witness component for every other subject to any countermodel of
//! X <= Y or A <= B. In the latter case put the subject asserted A on the
//! counterexample. This preserves the taxonomy and gives exactly A's row
//! as the subject's named types. Declaration-only subjects get Thing's row.

use super::*;

struct Scan<'a> {
    limits: &'a Limits,
    steps: usize,
}

fn local(p: &OPE) -> bool {
    p.named().as_str() != vocab::OWL_TOP_OBJECT_PROPERTY
}

impl Scan<'_> {
    fn tick(&mut self) -> Result<(), Error> {
        self.steps = self.steps.saturating_add(1);
        if self.steps.is_multiple_of(32) {
            poll(self.limits)?;
        }
        Ok(())
    }

    fn classes<'a>(
        &mut self,
        cs: impl IntoIterator<Item = &'a C>,
        depth: usize,
    ) -> Result<bool, Error> {
        for c in cs {
            if !self.class(c, depth)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn class(&mut self, c: &C, depth: usize) -> Result<bool, Error> {
        self.tick()?;
        let Some(next) = depth.checked_sub(1) else {
            return Ok(false);
        };
        Ok(match c {
            C::Class(_) => true,
            C::ObjectIntersectionOf(cs) | C::ObjectUnionOf(cs) => self.classes(cs, next)?,
            C::ObjectComplementOf(f) => self.class(f, next)?,
            C::ObjectSomeValuesFrom(p, f) | C::ObjectAllValuesFrom(p, f) => {
                local(p) && self.class(f, next)?
            }
            C::ObjectHasSelf(p) => local(p),
            C::ObjectMinCardinality(_, p, f)
            | C::ObjectMaxCardinality(_, p, f)
            | C::ObjectExactCardinality(_, p, f) => {
                local(p)
                    && match f {
                        Some(f) => self.class(f, next)?,
                        None => true,
                    }
            }
            _ => false,
        })
    }

    fn roles<'a>(&mut self, ps: impl IntoIterator<Item = &'a OPE>) -> Result<bool, Error> {
        for p in ps {
            self.tick()?;
            if !local(p) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn terminology(&mut self, k: &K) -> Result<bool, Error> {
        const DEPTH: usize = 128;
        Ok(match k {
            K::Declaration(_)
            | K::AnnotationAssertion { .. }
            | K::SubAnnotationPropertyOf(..)
            | K::AnnotationPropertyDomain(..)
            | K::AnnotationPropertyRange(..) => true,
            K::SubClassOf(a, b) => self.class(a, DEPTH)? && self.class(b, DEPTH)?,
            K::EquivalentClasses(cs) => self.classes(cs, DEPTH)?,
            K::DisjointClasses(cs) | K::DisjointUnion(_, cs) => self.classes(cs, DEPTH)?,
            K::ObjectPropertyDomain(p, c) | K::ObjectPropertyRange(p, c) => {
                local(p) && self.class(c, DEPTH)?
            }
            // An inclusion into the universal relation is tautological.
            K::SubObjectPropertyOf(sub, _) => match sub {
                SubObjectPropertyExpression::Expression(p) => local(p),
                SubObjectPropertyExpression::Chain(ps) => !ps.is_empty() && self.roles(ps)?,
            },
            K::EquivalentObjectProperties(ps) => self.roles(ps)?,
            K::DisjointObjectProperties(ps) => self.roles(ps)?,
            K::InverseObjectProperties(p, q) => local(p) && local(q),
            K::TransitiveObjectProperty(p)
            | K::SymmetricObjectProperty(p)
            | K::ReflexiveObjectProperty(p)
            | K::IrreflexiveObjectProperty(p)
            | K::AsymmetricObjectProperty(p)
            | K::FunctionalObjectProperty(p)
            | K::InverseFunctionalObjectProperty(p) => local(p),
            _ => false,
        })
    }
}

pub(in crate::classify) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let limits = session.limits;
    poll(limits)?;
    let start = Instant::now();
    let retained = sat.pre_plan_live_bytes_poll(session.held, limits)?;
    let accept = |n| {
        retained
            .checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let meter = &Meter::new(Some(&accept));
    let _scope = MeterScope::new(meter);
    let mut scan = Scan { limits, steps: 0 };
    let mut names = Vec::new();
    let mut declarations = Vec::new();
    let mut core = vec_with_cap_admitted(meter, rows.len(), limits)?;
    for &k in rows {
        scan.tick()?;
        match k {
            K::ClassAssertion(C::Class(c), Individual::Named(a)) if !index::is_anonymous(a) => {
                admit(meter.push(&mut names, (a, Some(c))), limits)?;
                // The assertion might contain the class's only occurrence.
                admit(meter.grow(c.as_str().len()), limits)?;
                admit(
                    meter.push(&mut declarations, K::Declaration(Entity::Class(c.clone()))),
                    limits,
                )?;
            }
            K::Declaration(Entity::NamedIndividual(a)) if !index::is_anonymous(a) => {
                admit(meter.push(&mut names, (a, None)), limits)?;
            }
            K::Declaration(Entity::NamedIndividual(_)) => return Ok(None),
            _ if scan.terminology(k)? => core.push(k),
            _ => return Ok(None),
        }
    }
    if declarations.is_empty() || names.len() > u32::MAX as usize {
        return Ok(None);
    }
    let mut work = 0usize;
    dl_rules::sort_polled(&mut names, &mut |n| {
        work = work.saturating_add(n);
        if work >= 32 {
            work = 0;
            poll(limits)?;
        }
        Ok::<(), Error>(())
    })?;
    let mut individuals = Vec::new();
    let mut asserted: Vec<Option<&Class>> = Vec::new();
    for (a, c) in names {
        scan.tick()?;
        if individuals.last() == Some(a) {
            if let Some(c) = c
                && asserted.last_mut().unwrap().replace(c).is_some()
            {
                return Ok(None);
            }
        } else {
            admit(meter.grow(a.as_str().len()), limits)?;
            admit(meter.push(&mut individuals, a.clone()), limits)?;
            admit(meter.push(&mut asserted, c), limits)?;
        }
    }
    let planning = start.elapsed();
    let ComponentOutcome::Complete(LiveComponent {
        sat: mut result,
        consistent: true,
        tax,
        stats,
        guard: mut held,
    }) = run_component(None, &core, &declarations, session, meter, retained)?
    else {
        return Ok(None);
    };
    let assembly = Instant::now();
    let mut agg = AggStats::default();
    agg.absorb(&stats);
    drop(stats);
    let roles = if let Some(split) = result.split_answer.take() {
        let Some(snapshot) = split.role_hierarchy else {
            return Ok(None);
        };
        snapshot
    } else if result.index.is_some() && !result.dirty {
        RoleHierarchySnapshot::capture(&result, &[], &[], meter, limits)?
    } else {
        return Ok(None);
    };
    drop(result);
    held.shrink(
        tax.estimated_bytes()
            .saturating_add(roles.owned_bytes_poll(&mut |_| scan.tick())?),
    );
    let mut node_insts = vec_with_cap_admitted(meter, tax.nodes().len(), limits)?;
    for _ in tax.nodes() {
        scan.tick()?;
        node_insts.push(Vec::<u32>::new());
    }
    // Sorted subjects make the last instance a visited stamp, even in a diamond.
    let mut stack = Vec::new();
    for (i, class) in asserted.into_iter().enumerate() {
        scan.tick()?;
        let Some(c) = class else { continue };
        let Some(root) = tax.node_of(c) else {
            return Ok(None);
        };
        if root == taxonomy::BOTTOM_NODE {
            return Ok(None);
        }
        admit(meter.push(&mut stack, root), limits)?;
        let id = i as u32;
        while let Some(node) = stack.pop() {
            scan.tick()?;
            if node == taxonomy::TOP_NODE || node_insts[node].last() == Some(&id) {
                continue;
            }
            admit(meter.push(&mut node_insts[node], id), limits)?;
            for &parent in &tax.node(node).parents {
                scan.tick()?;
                admit(meter.push(&mut stack, parent), limits)?;
            }
        }
    }
    admit(
        meter.grow(size_of::<SplitAnswer>().saturating_add(Interner::EMPTY_INIT_BYTES)),
        limits,
    )?;
    let outside = session.outside(
        rows,
        retained
            .saturating_sub(session.held)
            .saturating_add(meter.mark()),
    )?;
    poll(limits)?;
    let answer = Box::new(SplitAnswer {
        consistent: true,
        taxonomy: tax.clone(),
        individuals,
        node_insts,
        role_hierarchy: Some(roles),
    });
    let (answer_bytes, _) = answer.owned_bytes_poll(&mut |_| scan.tick())?;
    poll(limits)?;
    sat.reset_empty();
    sat.consistent = true;
    sat.dirty = false;
    // An interrupted DL reduction may have left its name filter active.
    // The projected answer contains only names from the current input.
    sat.reduced = false;
    sat.projected = true;
    sat.excluded.clear();
    sat.split_answer = Some(answer);
    let memory = session
        .held
        .saturating_add(answer_bytes)
        .saturating_add(sat.residual_outer_bytes());
    let stats = finish_stats(
        agg,
        planning,
        assembly.elapsed(),
        outside,
        memory,
        tax.estimated_bytes(),
        session.peak.get(),
        limits.threads,
        None,
        rows.len(),
    );
    Ok(Some((true, tax, stats)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::Arc;

    fn attempt(body: &str, limits: &Limits) -> Result<Option<(Taxonomy, Saturation)>, Error> {
        let doc =
            crate::ofn_read::parse(&format!("Prefix(:=<urn:test:>) Ontology({body})")).unwrap();
        let rows: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut sat = Saturation::new();
        let session = Session {
            limits,
            admitted: &Arc::default(),
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let result = classify(&mut sat, &rows, &session)?;
        if result.is_none() {
            assert!(!sat.projected && sat.split_answer.is_none());
        }
        Ok(result.map(|(_, tax, _)| (tax, sat)))
    }

    #[test]
    fn named_projection_reconstructs_the_original_signature() {
        let mut body = String::from(
            "
            EquivalentClasses(:A :Alias)
            SubClassOf(:A :B) SubClassOf(:A :C)
            SubClassOf(:B :D) SubClassOf(:C :D)
            SubClassOf(owl:Thing :Universal)
            SubObjectPropertyOf(:r owl:topObjectProperty)
            SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r)
            SubClassOf(:D ObjectUnionOf(:F :G))
            ClassAssertion(:A :z) ClassAssertion(:Alias :a)
            ClassAssertion(:OnlyHere :b)
            Declaration(NamedIndividual(:z)) Declaration(NamedIndividual(:unused))",
        );
        for i in 0..260 {
            body.push_str(&format!(" Declaration(Class(:Extra{i}))"));
        }
        let doc =
            crate::ofn_read::parse(&format!("Prefix(:=<urn:test:>) Ontology({body})")).unwrap();
        let rows: Vec<_> = doc.axioms.iter().map(|a| &a.kind).collect();
        let mut cold = Saturation::new();
        let expected = cold
            .classify(
                &rows,
                None,
                &Limits {
                    bounds: true,
                    no_projection: true,
                    threads: 1,
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(expected.complete && expected.consistent);
        for threads in [1, 4, 8] {
            for horn_memory in [None, Some(2 << 30)] {
                let limits = Limits {
                    bounds: true,
                    threads,
                    horn_memory,
                    ..Default::default()
                };
                let mut sat = Saturation::new();
                let result = sat.classify(&rows, None, &limits).unwrap();
                assert!(result.complete && result.consistent);
                assert!(sat.projected && sat.split_answer.is_some());
                assert_eq!(result.taxonomy, expected.taxonomy);
                assert_eq!(sat.realization(), cold.realization());
            }
        }
    }

    #[test]
    fn named_projection_declines_interactions_and_empty_sources() {
        for other in [
            "ClassAssertion(:B :x)",
            "SubClassOf(:A owl:Nothing)",
            "SubClassOf(:B ObjectOneOf(:z))",
            "EquivalentClasses(:B ObjectHasValue(:p :z))",
            "ObjectPropertyAssertion(:p :z :x)",
            "SameIndividual(:x :z)",
            "SubClassOf(:A ObjectAllValuesFrom(owl:topObjectProperty :B))",
            "SubObjectPropertyOf(owl:topObjectProperty :p)",
            "HasKey(:A (:p) ())",
        ] {
            assert!(
                attempt(
                    &format!("ClassAssertion(:A :x) {other}"),
                    &Limits::default()
                )
                .unwrap()
                .is_none(),
                "{other}"
            );
        }
    }

    #[test]
    fn named_projection_stops_during_scan_and_before_allocation() {
        let body = format!("ClassAssertion(:A :x) {}", "SubClassOf(:A :B) ".repeat(128));
        let calls = Arc::new(AtomicUsize::new(0));
        let limits = Limits {
            cancelled: Some(Arc::new(move || calls.fetch_add(1, Ordering::Relaxed) >= 1)),
            ..Default::default()
        };
        assert!(matches!(attempt(&body, &limits), Err(Error::Cancelled)));
        assert!(matches!(
            attempt(
                &body,
                &Limits {
                    deadline: Some(Instant::now()),
                    ..Default::default()
                }
            ),
            Err(Error::Timeout)
        ));
        assert!(matches!(
            attempt(
                &body,
                &Limits {
                    max_memory: Some(1),
                    ..Default::default()
                }
            ),
            Err(Error::Memory { .. })
        ));
    }
}
