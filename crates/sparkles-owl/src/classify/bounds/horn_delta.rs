//! Consume a retained lower run. Only the growth of the axiom list is
//! assumed here. The saturation checks the compiled program independently.
use super::*;

// Horn normalization sometimes leaves only an EL program. In that
// case the existing EL delta can seed the retained static contexts.
// Its seeder does not rebind references to shared propagation lists.
pub(in crate::classify) fn plain_el(ix: &Index) -> bool {
    ix.additive_el_compatible() && saturate::plain(ix) && ix.keys.is_empty()
}

pub(super) fn eligible(low: &Live<'_>, s: &Scratch<'_>, live: usize) -> bool {
    let l = s.limits;
    low.sat
        .kept
        .as_ref()
        .is_some_and(|k| k.tier == KeptTier::Horn && k.key.skip_dl)
        && low
            .sat
            .index
            .as_ref()
            .is_some_and(|ix| diff_horn::supported(ix) || (plain_el(ix) && !ix.has_shared_exist()))
        && !low.sat.entangled
        && l.charge.is_none()
        && l.deadline.is_none()
        && l.cancelled.is_none()
        && l.dl_work.is_none()
        && l.dl_attempt_work.is_none()
        && l.dl_attempt_width.is_none()
        && l.horn_memory.is_none()
        && !l.partial
        && l.max_memory.is_none_or(|m| live <= m / 2)
}

pub(super) fn extend<'m>(
    low: Live<'m>,
    base: &[&K],
    lower: &[K],
    more: &[K],
    session: &Session<'_>,
    retained: usize,
    s: &Scratch<'m>,
) -> Result<Option<Ran<'m>>, Error> {
    let mut scratch = Held::new(s.meter);
    let mut refs = Vec::new();
    scratch.reserve_vec(&mut refs, base.len() + lower.len() + more.len(), s)?;
    refs.extend_from_slice(base);
    refs.extend(lower.iter());
    let start = refs.len();
    refs.extend(more.iter());
    let changes = Changes {
        added: &refs[start..],
        removed: &[],
    };
    // The session accounts for the retained state itself while rebuilding.
    // Leave its grant intact until the replacement has been admitted.
    let Live { mut sat, mut held } = low;
    let with = retained
        .saturating_sub(session.held)
        .saturating_add(s.meter.mark() - held.bytes)
        .saturating_add(size_of::<Saturation>());
    let Some((ok, tax, stats)) = session.exact(&mut sat, &refs, Some(changes), with, true)? else {
        return Ok(None);
    };
    let bytes = stats
        .memory
        .saturating_sub(session.held.saturating_add(with))
        .saturating_sub(stats.taxonomy_memory)
        .saturating_add(size_of::<Saturation>());
    if bytes > held.bytes {
        held.grow(bytes - held.bytes, s)?;
    } else {
        held.release(held.bytes - bytes);
    }

    Ok(Some((Live { sat, held }, ok, tax, stats, with)))
}

#[cfg(test)]
mod tests {
    use super::super::tests::ontology;
    use super::*;

    #[test]
    fn horn_normalization_with_only_el_rules_uses_static_seeds() {
        let initial = ontology(
            "InverseObjectProperties(:p :q)
             SubClassOf(:A :B) SubClassOf(:B :C)
             SubClassOf(:X :Y) SubClassOf(:Y :Z)",
        );
        let extra = ontology("SubClassOf(:C :D)");
        let before: Vec<_> = initial.iter().map(|a| &a.kind).collect();
        let after: Vec<_> = before
            .iter()
            .copied()
            .chain(extra.iter().map(|a| &a.kind))
            .collect();
        let limits = Limits::default();
        let session = Session {
            limits: &limits,
            admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
            held: 0,
            peak: Cell::new(0),
            defer: Cell::new(false),
        };
        let mut sat = Saturation::new();
        sat.horn_lower = true;
        session
            .exact(&mut sat, &before, None, 0, true)
            .unwrap()
            .unwrap();
        assert!(sat.kept.as_ref().is_some_and(|k| k.tier == KeptTier::Horn));
        assert!(plain_el(sat.index.as_ref().unwrap()));
        let changes = Changes {
            added: &after[before.len()..],
            removed: &[],
        };
        let (ok, tax, stats) = session
            .exact(&mut sat, &after, Some(changes), 0, true)
            .unwrap()
            .unwrap();
        assert!(stats.incremental);
        assert_eq!(stats.cleared, 0);
        let (expected, reference, _) = session
            .exact(&mut Saturation::new(), &after, None, 0, true)
            .unwrap()
            .unwrap();
        assert_eq!(ok, expected);
        for a in reference.classes() {
            for b in reference.classes() {
                assert_eq!(tax.is_subclass(a, b), reference.is_subclass(a, b));
            }
        }
    }

    #[test]
    fn growing_horn_reuses_witnesses_and_detects_new_clashes() {
        let initial = ontology(
            "SubClassOf(:A ObjectSomeValuesFrom(:p :B))
            SubClassOf(:A ObjectAllValuesFrom(:p :C))
            SubClassOf(:B :D) SubClassOf(:E :A) SubClassOf(:E :F)
            DisjointClasses(:C :G) SubClassOf(:J :B)",
        );
        let extra = ontology(
            "SubClassOf(ObjectSomeValuesFrom(:p :D) :H)
            SubClassOf(ObjectIntersectionOf(:C :D) :I)
            SubClassOf(ObjectSomeValuesFrom(:p :I) :K)
            DisjointClasses(:F :H)",
        );
        let before: Vec<_> = initial.iter().map(|a| &a.kind).collect();
        let after: Vec<_> = before
            .iter()
            .copied()
            .chain(extra.iter().map(|a| &a.kind))
            .collect();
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
            sat.horn_lower = true;
            session
                .exact(&mut sat, &before, None, 0, true)
                .unwrap()
                .unwrap();
            let changes = Changes {
                added: &after[before.len()..],
                removed: &[],
            };
            let (ok, tax, stats) = session
                .exact(&mut sat, &after, Some(changes), 0, true)
                .unwrap()
                .unwrap();
            assert!(stats.incremental);
            assert_eq!(stats.cleared, 0);
            let (expected, reference, _) = session
                .exact(&mut Saturation::new(), &after, None, 0, true)
                .unwrap()
                .unwrap();
            assert_eq!(ok, expected);
            for a in reference.classes() {
                for b in reference.classes() {
                    assert_eq!(
                        tax.is_subclass(a, b),
                        reference.is_subclass(a, b),
                        "{a:?} {b:?}"
                    );
                }
            }
        }
    }
}
