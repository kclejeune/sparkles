//! Publish a complete settlement without replaying the lower program.
//!
//! A consistent upper leaves exactly the questions in the cap to settle.
//! Full tableau instead covers the whole signature. Both return named
//! generators, omitting positives implied by an earlier positive and the
//! lower order. Close that order before taking the quotient and lift types
//! through the new parents. This is not an adapter for partial proofs,
//! projection masks or lower refinements.

use super::*;
use definition_projection::{RoleHierarchySnapshot, build_taxonomy_with_session};
use taxonomy::{BOTTOM_NODE, TOP_NODE};

pub(super) struct Roles<'m> {
    value: RoleHierarchySnapshot,
    held: Held<'m>,
}

pub(super) fn capture<'m>(low: &Saturation, s: &Scratch<'m>) -> Result<Option<Roles<'m>>, Error> {
    let mark = s.meter.mark();
    let result = RoleHierarchySnapshot::capture(low, &[], &[], s.meter, s.limits);
    match result {
        Ok(value) => Ok(Some(Roles {
            value,
            held: Held::from_bytes(s.meter, s.meter.mark() - mark),
        })),
        Err(Error::Memory { .. }) => {
            s.meter.settle(mark, 0, 0);
            Ok(None)
        }
        Err(e) => {
            s.meter.settle(mark, 0, 0);
            Err(e)
        }
    }
}

/// The lookup table gives the exact original order without a second name
/// index. One representative per lower node carries its outgoing edges.
fn hierarchy(
    low: &Taxonomy,
    proved: &[K],
    session: &Session<'_>,
    retained: usize,
    s: &Scratch<'_>,
) -> Result<Option<Taxonomy>, Error> {
    let mut changed = false;
    for k in proved {
        if !s.spend(1)? {
            return Ok(None);
        }
        if !matches!(k, K::ClassAssertion(..)) {
            changed = true;
            break;
        }
    }
    if !changed {
        return Ok(Some(low.clone()));
    }
    let mark = s.meter.mark();
    let n = low.lookup_entries().len();
    if n > taxonomy::MAX_CLASS_COUNT {
        return Ok(None);
    }
    let mut classes = Vec::new();
    s.reserve(&mut classes, n)?;
    s.grow(n.saturating_mul(size_of::<(bool, Vec<u32>)>()))?;
    let mut subs = vec![(false, Vec::new()); n];
    s.grow(low.nodes().len().saturating_mul(size_of::<u32>()))?;
    let mut rep = vec![u32::MAX; low.nodes().len()];
    let mut top = Vec::new();
    for (i, &(node, member)) in low.lookup_entries().iter().enumerate() {
        if !s.spend(1)? {
            return Ok(None);
        }
        let node = node as usize;
        let class = &low.node(node).classes[member as usize];
        s.grow(class.as_str().len())?;
        classes.push(class.clone());
        match node {
            TOP_NODE => s.push(&mut top, i as u32)?,
            BOTTOM_NODE => subs[i].0 = true,
            _ if rep[node] == u32::MAX => rep[node] = i as u32,
            _ => {
                s.push(&mut subs[i].1, rep[node])?;
                s.push(&mut subs[rep[node] as usize].1, i as u32)?;
            }
        }
    }
    for (x, node) in low.nodes().iter().enumerate().skip(2) {
        let row = &mut subs[rep[x] as usize].1;
        for &y in &node.parents {
            if !s.spend(1)? {
                return Ok(None);
            }
            if y != TOP_NODE {
                s.push(row, rep[y])?;
            }
        }
    }
    for k in proved {
        if !s.spend(1)? {
            return Ok(None);
        }
        let K::SubClassOf(C::Class(a), C::Class(b)) = k else {
            if matches!(k, K::ClassAssertion(..)) {
                continue;
            }
            return Ok(None);
        };
        let (Some(x), Some(y)) = (low.node_of(a), low.node_of(b)) else {
            return Ok(None);
        };
        match (x, y) {
            (BOTTOM_NODE, _) | (_, TOP_NODE) => {}
            (TOP_NODE, BOTTOM_NODE) => return Ok(None),
            (TOP_NODE, _) => s.push(&mut top, rep[y])?,
            (_, BOTTOM_NODE) => subs[rep[x] as usize].0 = true,
            _ => s.push(&mut subs[rep[x] as usize].1, rep[y])?,
        }
    }
    for (_, row) in &mut subs {
        if !s.spend(1)? {
            return Ok(None);
        }
        if row.len() > 1 && ScanStop::finish(settlement::sort_unique(row, s))?.is_none() {
            return Ok(None);
        }
    }
    let Some(Some((tax, bytes))) =
        build_taxonomy_with_session(session, retained, s.meter, |stop, budget| {
            let closed = taxonomy::close_rows_admitted(&mut subs, &top, stop, budget)?;
            if closed.iter().any(|&i| subs[i as usize].0) {
                return Ok(None);
            }
            taxonomy::build_from_rows(&classes, &subs, &closed, s.limits.threads, stop, budget)
                .map(Some)
        })?
    else {
        return Ok(None);
    };
    drop((classes, rep, subs, top));
    s.meter.settle(mark, 0, bytes);
    Ok(Some(tax))
}

fn instances(
    low: &Taxonomy,
    tax: &Taxonomy,
    names: &[&NamedIndividual],
    types: &[u64],
    proved: &[K],
    s: &Scratch<'_>,
) -> Result<Option<Vec<Vec<u32>>>, Error> {
    let mut scratch = Held::new(s.meter);
    let mut seeds = Vec::new();
    for &pair in types {
        if !s.spend(1)? {
            return Ok(None);
        }
        let i = (pair >> 32) as u32;
        let n = pair as u32 as usize;
        if n == TOP_NODE {
            continue;
        }
        let Some(c) = low.node(n).classes.first() else {
            return Ok(None);
        };
        let Some(node) = tax.node_of(c) else {
            return Ok(None);
        };
        scratch.push_vec(&mut seeds, (i, node), s)?;
    }
    for k in proved {
        if !s.spend(1)? {
            return Ok(None);
        }
        match k {
            K::SubClassOf(C::Class(_), C::Class(_)) => {}
            K::ClassAssertion(C::Class(c), Individual::Named(ind)) => {
                let Ok(i) = names.binary_search(&ind) else {
                    return Ok(None);
                };
                let Some(node) = tax.node_of(c) else {
                    return Ok(None);
                };
                scratch.push_vec(&mut seeds, (i as u32, node), s)?;
            }
            _ => return Ok(None),
        }
    }
    if seeds.is_empty() {
        return Ok(Some(Vec::new()));
    }
    sort(&mut seeds, s.limits)?;
    s.grow(tax.nodes().len().saturating_mul(size_of::<Vec<u32>>()))?;
    let mut result = vec![Vec::new(); tax.nodes().len()];
    let mut stack = Vec::new();
    // Increasing individual order makes the last entry a visited flag.
    for (i, n) in seeds {
        if i as usize >= names.len() {
            return Ok(None);
        }
        scratch.push_vec(&mut stack, n, s)?;
        while let Some(x) = stack.pop() {
            if !s.spend(1)? {
                return Ok(None);
            }
            if x == TOP_NODE || result[x].last() == Some(&i) {
                continue;
            }
            if x == BOTTOM_NODE {
                return Ok(None);
            }
            s.push(&mut result[x], i)?;
            for &p in &tax.node(x).parents {
                if !s.spend(1)? {
                    return Ok(None);
                }
                scratch.push_vec(&mut stack, p, s)?;
            }
        }
    }
    Ok(Some(result))
}

pub(super) struct Settlement<'a> {
    pub low: &'a Taxonomy,
    pub names: &'a [&'a NamedIndividual],
    pub types: &'a [u64],
    pub proved: &'a [K],
}

impl Settlement<'_> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn publish(
        &self,
        sat: &mut Saturation,
        roles: Option<Roles<'_>>,
        rows: &[&K],
        session: &Session<'_>,
        retained: usize,
        start: Instant,
        s: &Scratch<'_>,
    ) -> Result<Option<(bool, Taxonomy, Stats)>, Error> {
        let Some(Roles { value, held }) = roles else {
            return Ok(None);
        };
        // The role snapshot arrived charged. On success it moves into the
        // answer, together with the new hierarchy (if any) and the types.
        let mark = s.meter.mark() - held.bytes;
        let mut kept = 0;
        let attempt = || {
            let Some(tax) = hierarchy(self.low, self.proved, session, retained, s)? else {
                return Ok(None);
            };
            let shared_taxonomy = tax.shares_storage(self.low);
            let Some(node_insts) =
                instances(self.low, &tax, self.names, self.types, self.proved, s)?
            else {
                return Ok(None);
            };
            let mut individuals = Vec::new();
            s.reserve(&mut individuals, self.names.len())?;
            for &name in self.names {
                if !s.spend(1)? {
                    return Ok(None);
                }
                s.grow(name.as_str().len())?;
                individuals.push(name.clone());
            }
            s.grow(size_of::<SplitAnswer>() + Interner::EMPTY_INIT_BYTES)?;
            let mut outside = session.outside(
                rows,
                retained
                    .saturating_sub(session.held)
                    .saturating_add(s.meter.mark()),
            )?;
            outside.taken = outside.horn + outside.disjunctive;
            let answer = Box::new(SplitAnswer {
                consistent: true,
                taxonomy: tax.clone(),
                individuals,
                node_insts,
                role_hierarchy: Some(value),
            });
            let owned = answer.owned_bytes();
            let need = session
                .held
                .saturating_add(owned)
                .saturating_add(sat.residual_outer_bytes())
                .saturating_add(Interner::EMPTY_INIT_BYTES);
            if !session.accept(need) {
                return Ok(None);
            }
            kept = if shared_taxonomy {
                owned.saturating_sub(taxonomy::taxonomy_owned_bytes(&tax))
            } else {
                owned
            };
            sat.reset_empty();
            sat.dirty = false;
            sat.consistent = true;
            sat.projected = true;
            sat.excluded.clear();
            sat.split_answer = Some(answer);
            let stats = Stats {
                tier: outside.tier(),
                outside_el: outside,
                threads: s.limits.threads.max(1),
                added: rows.len(),
                index: start.elapsed(),
                taxonomy_memory: tax.estimated_bytes(),
                memory: sat.retained_bytes(session.held, 0, 0),
                peak_memory: session.peak.get(),
                ..Stats::default()
            };
            Ok(Some((true, tax, stats)))
        };
        let result = attempt();
        drop(held);
        s.meter.settle(mark, 0, kept);
        match result {
            Err(Error::Memory { .. }) => Ok(None),
            result => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{class, classify, ontology};
    use super::*;

    #[test]
    fn complete_named_settlement_matches_replay_including_aliases_types_and_roles() {
        let initial = ontology(
            "SubClassOf(:A :B) SubClassOf(:Child :U) SubClassOf(:E :F)
             EquivalentClasses(:G :Alias) SubClassOf(:G :H)
             SubObjectPropertyOf(:p :q) ClassAssertion(:A :i) Declaration(NamedIndividual(:j))",
        );
        let rows: Vec<_> = initial.iter().map(|a| &a.kind).collect();
        let extra = ontology(
            "SubClassOf(:B :A) SubClassOf(:B :G) SubClassOf(:U owl:Nothing)
             SubClassOf(owl:Thing :E) ClassAssertion(:G :j)",
        );
        let proved: Vec<_> = extra.into_iter().map(|a| a.kind).collect();
        let limits = Limits::default();
        let (lower, low) = classify(&rows, &limits);
        let full: Vec<_> = rows.iter().copied().chain(&proved).collect();
        let (oracle, reference) = classify(&full, &limits);
        let names = [
            NamedIndividual::new("urn:bounds:i"),
            NamedIndividual::new("urn:bounds:j"),
        ];
        let names = [&names[0], &names[1]];
        let paid = std::sync::Arc::new(AtomicUsize::new(0));
        let session = Session {
            limits: &limits,
            admitted: &paid,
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
        let types = types(&low, &lower.taxonomy, &names, false, &s)
            .unwrap()
            .unwrap();
        let mut result = Saturation::new();
        let settlement = Settlement {
            low: &lower.taxonomy,
            names: &names,
            types: &types,
            proved: &proved,
        };
        let before = meter.mark();
        let (_, tax, _) = settlement
            .publish(
                &mut result,
                capture(&low, &s).unwrap(),
                &full,
                &session,
                0,
                Instant::now(),
                &s,
            )
            .unwrap()
            .unwrap();
        assert_eq!(
            meter.mark(),
            before + result.split_answer.as_ref().unwrap().owned_bytes()
        );
        assert!(tax.is_unsatisfiable(&class("Child")));
        for a in oracle.taxonomy.classes() {
            for b in oracle.taxonomy.classes() {
                assert_eq!(
                    tax.is_subclass(a, b),
                    oracle.taxonomy.is_subclass(a, b),
                    "{a:?} {b:?}"
                );
            }
        }
        assert_eq!(result.realization(), reference.realization());
        let mut found = false;
        assert_eq!(
            result.visit_property_hierarchy(true, &mut |p, _, parents| {
                for x in parents {
                    found |= p == "urn:bounds:p" && x == "urn:bounds:q";
                }
                true
            }),
            Some(true)
        );
        assert!(found);
        let bad = ontology("SubClassOf(:B ObjectSomeValuesFrom(:p :A))");
        let mark = meter.mark();
        let mut declined = Saturation::new();
        assert!(
            Settlement {
                proved: &[bad[0].kind.clone()],
                ..settlement
            }
            .publish(
                &mut declined,
                capture(&low, &s).unwrap(),
                &rows,
                &session,
                0,
                Instant::now(),
                &s
            )
            .unwrap()
            .is_none()
        );
        assert_eq!(meter.mark(), mark);
        assert!(declined.split_answer.is_none());
        // Stop after the hierarchy has already admitted its temporary rows.
        let cancel = Limits {
            cancelled: Some(std::sync::Arc::new(|| true)),
            ..Limits::default()
        };
        let stopped = Scratch {
            meter: &meter,
            limits: &cancel,
            work: Cell::new(RANGE_POLL_STEP - 2),
        };
        assert!(matches!(
            settlement.publish(
                &mut declined,
                capture(&low, &s).unwrap(),
                &full,
                &session,
                0,
                Instant::now(),
                &stopped,
            ),
            Err(Error::Cancelled)
        ));
        assert_eq!(meter.mark(), mark);
        assert!(declined.split_answer.is_none());
        let refuse = |_: usize| false;
        let tight = Meter::new(Some(&refuse));
        let scratch = Scratch {
            meter: &tight,
            limits: &limits,
            work: Cell::new(0),
        };
        assert!(capture(&low, &scratch).unwrap().is_none());
        assert_eq!(tight.mark(), 0);
    }
}
