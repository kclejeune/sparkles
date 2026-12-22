//! Run two independent plain upper certificates from the same immutable
//! normalization prefix. No fact, witness or exclusion from the lower
//! saturation is assumed to hold in either stronger program.
use super::*;

pub(super) fn eligible(l: &Limits) -> bool {
    threads_of(l) >= 2
        && l.charge.is_none()
        && l.max_memory.is_none()
        && l.horn_memory.is_none()
        && l.cancelled.is_none()
        && l.deadline.is_none()
        && l.dl_work.is_none()
        && l.dl_attempt_work.is_none()
        && l.dl_attempt_width.is_none()
        && !l.partial
}

pub(super) struct ResultRow {
    pub(super) upper: Option<Upper>,
    pub(super) work: usize,
    pub(super) peak: usize,
}

pub(super) fn run(
    base: &[&K],
    variants: [&[K]; 2],
    individuals: &[&NamedIndividual],
    seed: Option<std::sync::Arc<index::horn_base::Base>>,
    limits: &Limits,
) -> Result<Vec<ResultRow>, Error> {
    debug_assert!(eligible(limits));
    let limits = Limits {
        threads: threads_of(limits) / 2,
        ..limits.clone()
    };
    let results = par_map(&variants, 2, 1, |_, group| {
        let added = group[0];
        let admitted = std::sync::Arc::new(AtomicUsize::new(0));
        let session = Session {
            limits: &limits,
            admitted: &admitted,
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
        let mut refs = Vec::with_capacity(base.len() + added.len());
        refs.extend_from_slice(base);
        refs.extend(added.iter());
        let beside = vec_bytes(&refs) + Interner::EMPTY_INIT_BYTES + size_of::<Saturation>();
        let outcome = component_outcome(
            false,
            &session,
            &refs,
            beside,
            true,
            true,
            seed.clone(),
            &mut 0,
        )?;
        drop(refs);
        let upper = if let ComponentOutcome::Done(sat, true, tax, stats) = outcome {
            let state = stats
                .memory
                .saturating_sub(beside)
                .saturating_sub(stats.taxonomy_memory)
                .saturating_add(size_of::<Saturation>());
            s.grow(state.saturating_add(tax.estimated_bytes()))?;
            let types = types(&sat, &tax, individuals, false, &s)?;
            drop(sat);
            meter.free(state);
            if let Some(types) = types
                && let Some(rows) = closure(&tax, false, &s)?
            {
                Some(Upper {
                    tax,
                    rows,
                    types,
                    probed: false,
                    own: false,
                    direct: Box::default(),
                    bytes: meter.mark(),
                })
            } else {
                None
            }
        } else {
            None
        };
        Ok(ResultRow {
            upper,
            work: s.work.get(),
            peak: session.peak.get().max(meter.peak()).max(beside),
        })
    });
    results.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{class, ontology};
    use super::*;

    #[test]
    fn independent_picks_do_not_share_proofs_or_clashes() {
        let limits = Limits {
            threads: 2,
            ..Limits::default()
        };
        let axioms = ontology("Declaration(Class(:X)) SubClassOf(:B :D) DisjointClasses(:C :D)");
        let base: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let extra = |name: &str| K::SubClassOf(C::Class(class("X")), C::Class(class(name)));
        let picks = run(&base, [&[extra("B")], &[extra("C")]], &[], None, &limits).unwrap();
        for (i, pick) in picks.iter().enumerate() {
            let u = pick.upper.as_ref().unwrap();
            assert!(pick.peak >= u.bytes);
            let id = |name: &str| u.tax.node_of(&class(name)).unwrap() as u32;
            assert_eq!(u.rows.has(id("X"), id("D")), i == 0);
            assert_eq!(u.rows.has(id("X"), id("C")), i == 1);
        }
        assert!(!eligible(&Limits {
            max_memory: Some(1 << 25),
            ..limits
        }));
    }
}
