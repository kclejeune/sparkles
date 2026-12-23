//! Quotient a dense assertion graph by equalities already entailed by the
//! ontology. For a functional property, two edges with the same subject
//! have equal objects. Inverse functionality gives the dual rule. A single
//! pass suffices for soundness, even if more equalities hold after rewriting.
//!
//! Every accepted occurrence of an omitted name is rewritten to its image.
//! An original model satisfies the rewritten ontology and any model of the
//! latter extends by interpreting each omitted name at its image. The
//! representative's context therefore answers every named type query.

use super::*;
use Individual::Named;
use ObjectPropertyExpression::InverseOf;

#[derive(Default)]
struct Equal<'a> {
    ids: FxHashMap<&'a NamedIndividual, Option<usize>>,
    // Each entry stores its name, parent and component size.
    nodes: Vec<(&'a NamedIndividual, usize, usize)>,
}

impl<'a> Equal<'a> {
    fn root(&self, mut i: usize, scan: &mut TerminologyScan<'_>) -> Result<usize, Error> {
        while self.nodes[i].1 != i {
            scan.step()?;
            i = self.nodes[i].1;
        }
        Ok(i)
    }

    fn join(
        &mut self,
        a: &'a NamedIndividual,
        b: &'a NamedIndividual,
        held: &mut Held<'_>,
        scan: &mut TerminologyScan<'_>,
        s: &Scratch<'_>,
    ) -> Result<(), Error> {
        let mut index = |name| -> Result<usize, Error> {
            let id = held.map_entry(&mut self.ids, name, s)?;
            if let Some(i) = *id {
                return Ok(i);
            }
            let i = self.nodes.len();
            held.push_vec(&mut self.nodes, (name, i, 1), s)?;
            *id = Some(i);
            Ok(i)
        };
        let mut x = index(a)?;
        let mut y = index(b)?;
        x = self.root(x, scan)?;
        y = self.root(y, scan)?;
        if x != y {
            if self.nodes[x].2 < self.nodes[y].2 {
                std::mem::swap(&mut x, &mut y);
            }
            self.nodes[y].1 = x;
            self.nodes[x].2 += self.nodes[y].2;
        }
        Ok(())
    }
}

fn functional<'a>(
    rows: &[&'a K],
    require_dense: bool,
    held: &mut Held<'_>,
    scan: &mut TerminologyScan<'_>,
    s: &Scratch<'_>,
) -> Result<FxHashSet<(&'a ObjectProperty, bool)>, Error> {
    let mut roles = FxHashSet::default();
    let mut count = 0;
    for &k in rows {
        scan.step()?;
        count += usize::from(matches!(k, K::ObjectPropertyAssertion(..)));
        if let K::FunctionalObjectProperty(p) | K::InverseFunctionalObjectProperty(p) = k {
            let inverse =
                matches!(p, InverseOf(_)) ^ matches!(k, K::InverseFunctionalObjectProperty(_));
            held.insert_set(&mut roles, (p.named(), inverse), s)?;
        }
    }
    if require_dense && count < rows.len() / 2 {
        return Ok(FxHashSet::default());
    }
    if !roles.is_empty() {
        for &k in rows {
            scan.step()?;
            match k {
                K::InverseObjectProperties(p, q) => {
                    let reverse = matches!(p, InverseOf(_)) == matches!(q, InverseOf(_));
                    for inverse in [true, false] {
                        scan.step()?;
                        let a = (p.named(), inverse);
                        let b = (q.named(), inverse ^ reverse);
                        if roles.contains(&a) {
                            held.insert_set(&mut roles, b, s)?;
                        } else if roles.contains(&b) {
                            held.insert_set(&mut roles, a, s)?;
                        }
                    }
                }
                K::SymmetricObjectProperty(p) => {
                    for inverse in [true, false] {
                        scan.step()?;
                        let a = (p.named(), inverse);
                        let b = (p.named(), !inverse);
                        if roles.contains(&a) {
                            held.insert_set(&mut roles, b, s)?;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(roles)
}

type Image<'a> = FxHashMap<&'a NamedIndividual, &'a NamedIndividual>;

fn images<'a>(
    rows: &[&'a K],
    require_dense: bool,
    scan: &mut TerminologyScan<'_>,
    s: &Scratch<'_>,
) -> Result<Option<Image<'a>>, Error> {
    let mut held = Held::new(s.meter);
    let roles = functional(rows, require_dense, &mut held, scan, s)?;
    if require_dense && roles.is_empty() {
        return Ok(None);
    }
    let mut equal = Equal::default();
    for &k in rows {
        scan.step()?;
        if let K::SameIndividual(ns) = k {
            if ns.len() < 2 {
                return Ok(None);
            }
            let Some(Named(a)) = ns.first() else {
                return Ok(None);
            };
            for n in ns.iter().skip(1) {
                scan.step()?;
                let Named(b) = n else { return Ok(None) };
                equal.join(a, b, &mut held, scan, s)?;
            }
        }
    }
    if !roles.is_empty() {
        let mut first = FxHashMap::default();
        for &k in rows {
            scan.step()?;
            if let K::ObjectPropertyAssertion(p, Named(a), Named(b)) = k {
                let ra = match equal.ids.get(a).copied().flatten() {
                    Some(i) => equal.nodes[equal.root(i, scan)?].0,
                    None => a,
                };
                let rb = match equal.ids.get(b).copied().flatten() {
                    Some(i) => equal.nodes[equal.root(i, scan)?].0,
                    None => b,
                };
                for (rev, x, y) in [(false, ra, rb), (true, rb, ra)] {
                    scan.step()?;
                    let role = (p.named(), rev ^ matches!(p, InverseOf(_)));
                    if roles.contains(&role) {
                        let entry = held.map_entry(&mut first, (role, x), s)?;
                        if let Some(prev) = *entry {
                            equal.join(prev, y, &mut held, scan, s)?;
                        } else {
                            *entry = Some(y);
                        }
                    }
                }
            }
        }
    }
    let mut image = Image::default();
    for (i, &(name, _, _)) in equal.nodes.iter().enumerate() {
        scan.step()?;
        let root = equal.root(i, scan)?;
        if root != i {
            s.hash_map_insert(&mut image, name, equal.nodes[root].0)?;
        }
    }
    Ok((!image.is_empty()).then_some(image))
}

pub(super) fn classify(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    retained: usize,
    effort: &mut Effort,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let start = Instant::now();
    let limits = session.limits;
    let accept = |n| {
        retained
            .checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        meter: &meter,
        limits,
        work: Cell::new(0),
    };
    let mut scan = TerminologyScan { limits, steps: 0 };
    let Some(image) = images(rows, true, &mut scan, &s)? else {
        return Ok(None);
    };
    let mut made = MeteredAxioms::new(&meter);
    let mut refs = Vec::new();
    {
        let mut held = Held::new(&meter);
        let mut seen = FxHashSet::default();
        let mut types = FxHashSet::default();
        let rep = |a| image.get(a).copied().unwrap_or(a);
        for &k in rows {
            scan.step()?;
            match k {
                K::SameIndividual(_) => continue,
                // A declaration contributes only the name, restored by
                // type_copies after checking the representative's context.
                K::Declaration(Entity::NamedIndividual(n)) if image.contains_key(n) => continue,
                K::ObjectPropertyAssertion(p, Named(a), Named(b)) => {
                    let (x, y) = (rep(a), rep(b));
                    if !held.insert_set(&mut seen, (p, x, y), &s)? {
                        continue;
                    }
                    if x != a || y != b {
                        let mut staging = Held::new(&meter);
                        staging.grow(
                            p.named()
                                .as_str()
                                .len()
                                .saturating_add(x.as_str().len())
                                .saturating_add(y.as_str().len()),
                            &s,
                        )?;
                        made.push(
                            K::ObjectPropertyAssertion(
                                p.clone(),
                                Named(x.clone()),
                                Named(y.clone()),
                            ),
                            &s,
                        )?;
                        continue;
                    }
                }
                K::ClassAssertion(c, Named(a))
                    if matches!(c, C::Class(_))
                        || matches!(c,C::ObjectSomeValuesFrom(_,f) if matches!(&**f,C::Class(_))) =>
                {
                    let x = rep(a);
                    if !held.insert_set(&mut types, (c, x), &s)? {
                        continue;
                    }
                    if x != a {
                        let mut staging = Held::new(&meter);
                        staging.grow(
                            dl_reduce::ce_retained_bytes(c).saturating_add(x.as_str().len()),
                            &s,
                        )?;
                        made.push(K::ClassAssertion(c.clone(), Named(x.clone())), &s)?;
                        continue;
                    }
                }
                _ => {
                    let mut unsupported = false;
                    visit_axiom_entities(k, &mut |e| {
                        scan.step()?;
                        if let EntityRef::NamedIndividual(n) = e {
                            unsupported |= image.contains_key(n);
                        }
                        Ok::<_, Error>(())
                    })?;
                    if unsupported {
                        return Ok(None);
                    }
                }
            }
            s.push(&mut refs, k)?;
        }
    }
    for k in made.as_slice() {
        scan.step()?;
        s.push(&mut refs, k)?;
    }
    if refs.len() > rows.len() / 2 {
        return Ok(None);
    }
    let mut copies = individuals::Copies::default();
    s.reserve(&mut copies.names, image.len())?;
    for &name in image.keys() {
        scan.step()?;
        s.grow(name.as_str().len())?;
        copies.bytes += name.as_str().len();
        copies.names.push((name.clone(), 0));
    }
    copies.bytes += vec_bytes(&copies.names);
    s.grow(Interner::EMPTY_INIT_BYTES + size_of::<Saturation>())?;
    let mut trial = Saturation::new();
    let mut outside = session.outside(
        rows,
        retained
            .saturating_sub(session.held)
            .saturating_add(meter.mark()),
    )?;
    let assigned = prefers_assigned(&refs, limits)?;
    let planning = start.elapsed();
    let Some((ok, tax, mut stats)) = classify_inner(
        &mut trial,
        &refs,
        session,
        retained.saturating_add(meter.mark()),
        true,
        effort,
        assigned,
        None,
        None,
    )?
    else {
        return Ok(None);
    };
    let assembly = Instant::now();
    for (name, ex) in &mut copies.names {
        scan.step()?;
        let Some(id) = trial.interner.individuals.get(image[&*name]) else {
            return Ok(None);
        };
        let Some(e) = trial.interner.get(&Node::Nominal(id)) else {
            return Ok(None);
        };
        if !trial.interner.met_individuals[id as usize] || !trial.has_context(e) {
            return Ok(None);
        }
        *ex = e;
    }
    outside.taken = outside.horn + outside.disjunctive;
    stats.index += planning + assembly.elapsed();
    stats.outside_el = outside;
    stats.tier = outside.tier();
    stats.memory = stats.memory.saturating_add(copies.bytes);
    stats.added = rows.len();
    trial.type_copies = copies;
    trial.query_cache_parent = sat.query_cache_parent.clone();
    trial.distinct_axioms = sat.distinct_axioms;
    trial.incremental_intent = sat.incremental_intent;
    trial.no_counting = sat.no_counting;
    *sat = trial;
    Ok(Some((ok, tax, stats)))
}

/// Quotient a cold Horn ontology with many entailed individual equalities
/// (`SameIndividual` and functional/inverse-functional assertions) before
/// Horn saturation, restoring omitted individuals' types from their
/// representatives' contexts.
pub(in crate::classify) fn classify_horn(
    sat: &mut Saturation,
    rows: &[&K],
    session: &Session<'_>,
    min_aliases: usize,
) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
    let start = Instant::now();
    let limits = session.limits;
    let retained = sat.pre_plan_live_bytes_poll(session.held, limits)?;
    let accept = |n| {
        retained
            .checked_add(n)
            .is_some_and(|total| session.accept(total))
    };
    let meter = Meter::new(Some(&accept));
    let s = Scratch {
        meter: &meter,
        limits,
        work: Cell::new(0),
    };
    let mut scan = TerminologyScan { limits, steps: 0 };
    let Some(image) = images(rows, false, &mut scan, &s)? else {
        return Ok(None);
    };
    if image.len() < min_aliases {
        return Ok(None);
    }
    let mut made = MeteredAxioms::new(&meter);
    let mut refs = Vec::new();
    {
        let mut held = Held::new(&meter);
        let mut seen = FxHashSet::default();
        let mut types = FxHashSet::default();
        let mut kept_reps = FxHashSet::default();
        let rep = |a| image.get(a).copied().unwrap_or(a);
        for &k in rows {
            scan.step()?;
            match k {
                K::SameIndividual(_) => continue,
                K::Declaration(Entity::NamedIndividual(n)) if image.contains_key(n) => continue,
                K::ObjectPropertyAssertion(p, Named(a), Named(b)) => {
                    let (x, y) = (rep(a), rep(b));
                    held.insert_set(&mut kept_reps, x, &s)?;
                    held.insert_set(&mut kept_reps, y, &s)?;
                    if !held.insert_set(&mut seen, (p, x, y), &s)? {
                        continue;
                    }
                    if x != a || y != b {
                        let mut staging = Held::new(&meter);
                        staging.grow(
                            p.named()
                                .as_str()
                                .len()
                                .saturating_add(x.as_str().len())
                                .saturating_add(y.as_str().len()),
                            &s,
                        )?;
                        made.push(
                            K::ObjectPropertyAssertion(
                                p.clone(),
                                Named(x.clone()),
                                Named(y.clone()),
                            ),
                            &s,
                        )?;
                        continue;
                    }
                }
                K::ClassAssertion(c, Named(a))
                    if matches!(c, C::Class(_))
                        || matches!(c, C::ObjectSomeValuesFrom(_, f) if matches!(&**f, C::Class(_))) =>
                {
                    let x = rep(a);
                    held.insert_set(&mut kept_reps, x, &s)?;
                    if !held.insert_set(&mut types, (c, x), &s)? {
                        continue;
                    }
                    if x != a {
                        let mut staging = Held::new(&meter);
                        staging.grow(
                            dl_reduce::ce_retained_bytes(c).saturating_add(x.as_str().len()),
                            &s,
                        )?;
                        made.push(K::ClassAssertion(c.clone(), Named(x.clone())), &s)?;
                        continue;
                    }
                }
                _ => {
                    let mut unsupported = false;
                    visit_axiom_entities(k, &mut |e| {
                        scan.step()?;
                        if let EntityRef::NamedIndividual(n) = e {
                            unsupported |= image.contains_key(n);
                        }
                        Ok::<_, Error>(())
                    })?;
                    if unsupported {
                        return Ok(None);
                    }
                }
            }
            s.push(&mut refs, k)?;
        }
        // Ensure every representative that absorbed at least one alias has a
        // context in the quotiented saturation, even if it only occurred in
        // `SameIndividual`.
        for &r in image.values() {
            scan.step()?;
            if held.insert_set(&mut kept_reps, r, &s)? {
                let mut staging = Held::new(&meter);
                staging.grow(
                    crate::vocab::OWL_THING
                        .len()
                        .saturating_add(r.as_str().len()),
                    &s,
                )?;
                made.push(K::ClassAssertion(thing(), Named(r.clone())), &s)?;
            }
        }
    }
    for k in made.as_slice() {
        scan.step()?;
        s.push(&mut refs, k)?;
    }
    let mut copies = individuals::Copies::default();
    s.reserve(&mut copies.names, image.len())?;
    for &name in image.keys() {
        scan.step()?;
        s.grow(name.as_str().len())?;
        copies.bytes += name.as_str().len();
        copies.names.push((name.clone(), 0));
    }
    copies.bytes += vec_bytes(&copies.names);
    s.grow(Interner::EMPTY_INIT_BYTES + size_of::<Saturation>())?;
    let mut trial = Saturation::new();
    let mut outside = session.outside(
        rows,
        retained
            .saturating_sub(session.held)
            .saturating_add(meter.mark()),
    )?;
    let planning = start.elapsed();
    let mut run_peak = session.peak.get();
    let trial_held = retained.saturating_add(meter.mark());
    let (ok, tax, mut stats) = match trial.run(
        &refs,
        None,
        trial_held,
        limits,
        session.admitted,
        &mut run_peak,
        true,
        AttemptProvenance::Ineligible,
    ) {
        Ok(res) => res,
        Err(Error::Memory { .. } | Error::Timeout) => return Ok(None),
        Err(e) => return Err(e),
    };
    session.peak.set(session.peak.get().max(run_peak));
    let Some(tax) = tax else {
        return Ok(None);
    };
    if !trial.excluded.is_empty() || trial.partial.is_some() {
        return Ok(None);
    }
    let assembly = Instant::now();
    if ok {
        for (name, ex) in &mut copies.names {
            scan.step()?;
            let Some(id) = trial.interner.individuals.get(image[&*name]) else {
                return Ok(None);
            };
            let Some(e) = trial.interner.get(&Node::Nominal(id)) else {
                return Ok(None);
            };
            if !trial.interner.met_individuals[id as usize] || !trial.has_context(e) {
                return Ok(None);
            }
            *ex = e;
        }
    }
    // An inconsistent answer needs the original names without looking up their
    // types. The copies also tell the next edit to discard the projected index.
    outside.taken = outside.horn + outside.disjunctive;
    stats.index += planning + assembly.elapsed();
    stats.outside_el = outside;
    stats.tier = outside.tier();
    // The trial included the old state and all planning storage in its baseline.
    // Only the caller's rows and the alias table stay beside the new answer.
    stats.memory = stats
        .memory
        .saturating_sub(trial_held.saturating_sub(session.held))
        .saturating_add(copies.bytes);
    stats.added = rows.len();
    trial.type_copies = copies;
    trial.query_cache_parent = sat.query_cache_parent.clone();
    trial.distinct_axioms = sat.distinct_axioms;
    trial.incremental_intent = sat.incremental_intent;
    trial.no_counting = sat.no_counting;
    *sat = trial;
    Ok(Some((ok, tax, stats)))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{classify as whole, ontology};
    use super::*;

    fn dense() -> String {
        let mut text = String::from(
            "
            InverseObjectProperties(:p :q)
            FunctionalObjectProperty(:q)
            SameIndividual(:other :a0)
            ClassAssertion(:B :other)
            SubClassOf(:B ObjectUnionOf(:A :C))
            ObjectPropertyDomain(:p :D)",
        );
        for i in 0..6 {
            for j in 0..6 {
                text.push_str(&format!(" ObjectPropertyAssertion(:p :a{i} :b{j})"));
            }
        }
        text
    }

    fn attempt(body: &str, limits: &Limits) -> Result<Option<(Taxonomy, Saturation)>, Error> {
        let axioms = ontology(body);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let session = Session {
            limits,
            admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let mut sat = Saturation::new();
        let retained = sat.pre_plan_live_bytes_poll(0, limits)?;
        Ok(
            classify(&mut sat, &rows, &session, retained, &mut Effort::default())?
                .map(|(_, tax, _)| (tax, sat)),
        )
    }

    #[test]
    fn equality_quotient_restores_named_types() {
        let body = dense();
        let axioms = ontology(&body);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let (reference, original) = whole(
            &rows,
            &Limits {
                bounds: false,
                ..Limits::default()
            },
        );
        assert!(reference.complete);
        for threads in [1, 4] {
            let (tax, projected) = attempt(
                &body,
                &Limits {
                    threads,
                    ..Limits::default()
                },
            )
            .unwrap()
            .unwrap();
            assert_eq!(projected.type_copies.names.len(), 6);
            assert_eq!(tax.nodes(), reference.taxonomy.nodes());
            assert_eq!(projected.realization(), original.realization());
        }
    }

    #[test]
    fn declared_alias_keeps_the_representatives_types() {
        let mut body = dense();
        for i in 0..6 {
            body.push_str(&format!(" Declaration(NamedIndividual(:a{i}))"));
        }
        let axioms = ontology(&body);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let (reference, original) = whole(
            &rows,
            &Limits {
                bounds: false,
                ..Limits::default()
            },
        );
        assert!(reference.complete);
        let (tax, projected) = attempt(&body, &Limits::default()).unwrap().unwrap();
        assert_eq!(tax.nodes(), reference.taxonomy.nodes());
        assert_eq!(projected.type_copies.names.len(), 6);
        assert_eq!(projected.realization(), original.realization());
    }

    #[test]
    fn alias_projection_declines_other_occurrences_and_honours_limits() {
        let mut body = dense();
        body.push_str(" DifferentIndividuals(:a0 :a1)");
        assert!(attempt(&body, &Limits::default()).unwrap().is_none());
        let limits = Limits {
            charge: Some(std::sync::Arc::new(|_| false)),
            ..Limits::default()
        };
        assert!(matches!(
            attempt(&dense(), &limits),
            Err(Error::Memory { .. })
        ));
    }

    #[test]
    fn inconsistent_horn_quotient_keeps_aliases_until_the_next_edit() {
        use crate::classify::Changes;

        let mut body = String::from("ClassAssertion(:C :a0)");
        let mut expected = Vec::new();
        for i in 0..256 {
            body.push_str(&format!(" SameIndividual(:a{i} :b{i})"));
            for prefix in ["a", "b"] {
                expected.push(NamedIndividual::new(format!("urn:bounds:{prefix}{i}")));
            }
        }
        expected.sort();
        let axioms = ontology(&body);
        let contradiction = ontology("SubClassOf(:C owl:Nothing)");
        let mut rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        rows.push(&contradiction[0].kind);
        let limits = Limits {
            bounds: true,
            ..Limits::default()
        };
        let (out, mut sat) = whole(&rows, &limits);
        assert!(out.complete && !out.consistent);
        let real = sat.realization().unwrap();
        assert!(!real.consistent);
        assert_eq!(real.types.len(), 512);
        assert!(real.types.iter().map(|(name, _)| name).eq(&expected));
        assert_eq!(sat.type_copies.names.len(), 256);

        let removed = [rows.pop().unwrap()];
        let changes = Changes {
            added: &[],
            removed: &removed,
        };
        let edited = sat.classify(&rows, Some(changes), &limits).unwrap();
        let (fresh, reference) = whole(&rows, &limits);
        assert!(edited.complete && edited.consistent);
        assert_eq!(edited.taxonomy, fresh.taxonomy);
        assert_eq!(sat.realization(), reference.realization());
    }

    #[test]
    fn horn_equality_quotient_matches_direct_classification_and_realization() {
        let body = "
            FunctionalObjectProperty(:f)
            ObjectPropertyRange(:f :R)
            SubClassOf(:A :B)
            SameIndividual(:i1 :i2 :i3)
            SameIndividual(:only_same_a :only_same_b)
            ClassAssertion(:A :i1)
            ObjectPropertyAssertion(:f :i2 :y1)
            ObjectPropertyAssertion(:f :i3 :y2)
            ClassAssertion(:C :y1)
        ";
        let axioms = ontology(body);
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let (reference, original) = whole(&rows, &Limits::default());
        assert!(reference.complete && reference.consistent);
        for threads in [1, 4] {
            let limits = Limits {
                threads,
                ..Limits::default()
            };
            let session = Session {
                limits: &limits,
                admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
                held: 0,
                peak: Cell::new(0),
                defer: Cell::new(false),
            };
            let mut sat = Saturation::new();
            let (ok, tax, stats) = classify_horn(&mut sat, &rows, &session, 1)
                .unwrap()
                .expect("horn alias quotient should apply");
            assert!(ok);
            assert_eq!(
                stats.memory,
                sat.retained_bytes(session.held, vec_bytes(&sat.last_roots), sat.worlds_bytes())
                    + stats.taxonomy_memory
                    + sat.type_copies.bytes
            );
            assert_eq!(tax.nodes(), reference.taxonomy.nodes());
            assert_eq!(sat.realization(), original.realization());
        }
    }
}
