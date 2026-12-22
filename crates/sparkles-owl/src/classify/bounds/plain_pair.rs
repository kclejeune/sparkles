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
    pub(super) peak: usize,
}

pub(super) fn run(
    base: &[&K],
    variants: [&[K]; 2],
    individuals: &[&NamedIndividual],
    seed: Option<std::sync::Arc<index::horn_base::Base>>,
    parent: &Scratch<'_>,
) -> Result<Vec<ResultRow>, Error> {
    let limits = parent.limits;
    debug_assert!(eligible(limits));
    let limits = Limits {
        threads: threads_of(limits) / 2,
        ..limits.clone()
    };
    let run_one = |added: &[K], s: &Scratch<'_>| -> Result<ResultRow, Error> {
        let meter = s.meter;
        let admitted = std::sync::Arc::new(AtomicUsize::new(0));
        let session = Session {
            limits: &limits,
            admitted: &admitted,
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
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
            let types = types(&sat, &tax, individuals, false, s)?;
            drop(sat);
            meter.free(state);
            if let Some(types) = types
                && let Some(rows) = closure(&tax, false, s)?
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
            peak: session.peak.get().max(meter.peak()).max(beside),
        })
    };
    // Reserve disjoint portions of the caller's remaining scans. Join
    // and debit both portions even when one certificate is declined.
    let remaining = ROW_WORK.saturating_sub(parent.work.get());
    let scans = AtomicUsize::new(0);
    let results = par_map(&variants, 2, 1, |i, group| {
        let share = remaining / 2 + usize::from(i < remaining % 2);
        let start = ROW_WORK - share;
        let meter = Meter::new(None);
        let s = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(start),
        };
        let result = run_one(group[0], &s);
        scans.fetch_add(
            s.work.get().saturating_sub(start).min(share),
            Ordering::Relaxed,
        );
        result
    });
    parent.work.set(parent.work.get() + scans.into_inner());
    results.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::super::tests::{class, ontology};
    use super::*;

    #[test]
    fn r2_both_picks_spend_only_the_remaining_rows() {
        let limits = Limits {
            threads: 2,
            ..Limits::default()
        };
        let axioms = ontology("Declaration(Class(:X)) SubClassOf(:B :D) SubClassOf(:C :D)");
        let base: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let extra = |name: &str| K::SubClassOf(C::Class(class("X")), C::Class(class(name)));
        let meter = Meter::new(None);
        for remaining in [0, 1, 3] {
            let parent = Scratch {
                meter: &meter,
                limits: &limits,
                work: Cell::new(ROW_WORK - remaining),
            };
            let picks = run(&base, [&[extra("B")], &[extra("C")]], &[], None, &parent).unwrap();
            assert!(picks.iter().all(|p| p.upper.is_none()));
            assert_eq!(parent.work.get(), ROW_WORK);
        }
    }

    #[test]
    fn independent_picks_do_not_share_proofs_or_clashes() {
        let limits = Limits {
            threads: 2,
            ..Limits::default()
        };
        let axioms = ontology("Declaration(Class(:X)) SubClassOf(:B :D) DisjointClasses(:C :D)");
        let base: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let extra = |name: &str| K::SubClassOf(C::Class(class("X")), C::Class(class(name)));
        let meter = Meter::new(None);
        let parent = Scratch {
            meter: &meter,
            limits: &limits,
            work: Cell::new(0),
        };
        let picks = run(&base, [&[extra("B")], &[extra("C")]], &[], None, &parent).unwrap();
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
