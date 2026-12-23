//! Consume a retained lower run. Only the growth of the axiom list is
//! assumed here. The saturation checks the compiled program independently.
use super::*;

// Horn normalization sometimes leaves only an EL program. In that
// case the existing EL delta can seed the retained static contexts.
// Its seeder does not rebind references to shared propagation lists.
pub(in crate::classify) fn plain_el(ix: &Index) -> bool {
    ix.additive_el_compatible() && saturate::plain(ix) && ix.keys.is_empty()
}

/// An explicit Horn ceiling also bounds preparation, the old and new
/// dictionaries, the seeder and publication. Use the same paid high water
/// as the enclosing call, but never turn a previous payment into headroom.
fn ceiling(l: &Limits) -> usize {
    l.horn_memory
        .unwrap_or(usize::MAX)
        .min(super::super::HORN_MEMORY_CEILING)
        .min(l.max_memory.unwrap_or(usize::MAX))
}

pub(super) fn candidate(l: &Limits, live: usize) -> bool {
    !l.partial
        && l.deadline.is_none()
        && l.cancelled.is_none()
        && l.dl_work.is_none()
        && l.dl_attempt_work.is_none()
        && l.dl_attempt_width.is_none()
        && match l.horn_memory {
            None => l.charge.is_none(),
            Some(_) => live < ceiling(l),
        }
}

pub(super) fn bounded<T>(session: &Session<'_>, run: impl FnOnce(&Session<'_>) -> T) -> T {
    if session.limits.horn_memory.is_none() {
        return run(session);
    }
    let cap = ceiling(session.limits);
    let limits = Limits {
        max_memory: Some(cap),
        horn_memory: Some(cap),
        ..session.limits.clone()
    };
    let local = Session {
        limits: &limits,
        admitted: session.admitted,
        peak: session.peak.clone(),
        held: session.held,
        defer: Cell::new(false),
    };
    let result = run(&local);
    session.peak.set(session.peak.get().max(local.peak.get()));
    result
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
        && candidate(l, live)
        && if l.horn_memory.is_some() {
            // The replacement index overlaps the old graph. This is a
            // minimum preflight. The rebuild charges actual growth too.
            live.checked_add(low.sat.index.as_ref().unwrap().bytes())
                .is_some_and(|peak| peak <= ceiling(l))
        } else {
            l.max_memory.is_none_or(|m| live <= m / 2)
        }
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
    poll(s.limits)?;
    let Some(len) = base
        .len()
        .checked_add(lower.len())
        .and_then(|n| n.checked_add(more.len()))
    else {
        return Ok(None);
    };
    let start = len - more.len();
    if s.limits.horn_memory.is_some() {
        let Some(peak) = len
            .max(4)
            .checked_mul(size_of::<&K>())
            .and_then(|n| n.checked_add(retained))
            .and_then(|n| n.checked_add(s.meter.mark()))
            .and_then(|n| n.checked_add(low.sat.index.as_ref()?.bytes()))
        else {
            return Ok(None);
        };
        if peak > ceiling(s.limits) || !session.accept(peak) {
            return Ok(None);
        }
    }
    scratch.reserve_vec(&mut refs, len, s)?;
    let mut scan = TerminologyScan {
        limits: s.limits,
        steps: 0,
    };
    for k in base.iter().copied().chain(lower).chain(more) {
        scan.step()?;
        refs.push(k);
    }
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
    let Some((ok, tax, stats)) = bounded(session, |inner| {
        inner.exact(&mut sat, &refs, Some(changes), with, true)
    })?
    else {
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
    use super::super::tests::{class, ontology};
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
        let limits = Limits {
            threads: 1,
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
    fn static_el_reuse_keeps_existential_disjointness_class_satisfiable() {
        let initial = ontology(
            "InverseObjectProperties(:p :q)
             SubClassOf(:A ObjectSomeValuesFrom(:r :C))
             Declaration(Class(:D))",
        );
        let extra = ontology("DisjointClasses(:D ObjectSomeValuesFrom(:r :C))");
        let before: Vec<_> = initial.iter().map(|a| &a.kind).collect();
        let after: Vec<_> = before
            .iter()
            .copied()
            .chain(extra.iter().map(|a| &a.kind))
            .collect();
        let limits = Limits {
            threads: 1,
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
        let (ok, tax, _) = session
            .exact(&mut sat, &after, Some(changes), 0, true)
            .unwrap()
            .unwrap();
        let (expected, reference, _) = session
            .exact(&mut Saturation::new(), &after, None, 0, true)
            .unwrap()
            .unwrap();
        assert_eq!(ok, expected);
        let a = class("A");
        assert!(
            !tax.is_unsatisfiable(&a),
            ":A must remain satisfiable when adding disjointness with an existential"
        );
        for c1 in reference.classes() {
            for c2 in reference.classes() {
                assert_eq!(tax.is_subclass(c1, c2), reference.is_subclass(c1, c2));
            }
        }
    }

    #[test]
    fn horn_continuation_admits_high_fanout_todo_capacity_and_worker_queue() {
        let mut src = String::from(
            "SubClassOf(:Seed ObjectSomeValuesFrom(:p :B))
             SubClassOf(:Seed ObjectAllValuesFrom(:p :C))
             Declaration(Class(:Target)) ",
        );
        for i in 0..512 {
            src.push_str(&format!("SubClassOf(:N{i} :Seed) "));
        }
        let initial = ontology(&src);
        let mut extra_src = String::new();
        for i in 0..512 {
            extra_src.push_str(&format!("SubClassOf(:N{i} :Target) "));
        }
        let extra = ontology(&extra_src);
        let before: Vec<_> = initial.iter().map(|a| &a.kind).collect();
        let after: Vec<_> = before
            .iter()
            .copied()
            .chain(extra.iter().map(|a| &a.kind))
            .collect();

        let limits = Limits {
            threads: 1,
            ..Limits::default()
        };
        let admitted = std::sync::Arc::new(AtomicUsize::new(0));
        let mut peak = 0usize;
        let mut sat = Saturation::new();
        sat.horn_lower = true;
        sat.skip_dl = true;
        sat.run(
            &before,
            None,
            0,
            &limits,
            &admitted,
            &mut peak,
            false,
            AttemptProvenance::Ineligible,
        )
        .unwrap();
        let changes = Changes {
            added: &after[before.len()..],
            removed: &[],
        };
        let mut cont_peak = 0usize;
        let (ok, _, stats) = sat
            .run(
                &after,
                Some(changes),
                0,
                &limits,
                &std::sync::Arc::new(AtomicUsize::new(0)),
                &mut cont_peak,
                false,
                AttemptProvenance::Ineligible,
            )
            .unwrap();
        assert!(stats.incremental);
        assert_eq!(stats.cleared, 0);
        assert!(ok);
        let peak_unbounded = stats.peak_memory;
        assert!(
            peak_unbounded > stats.memory,
            "expected continuation peak ({peak_unbounded}) to exceed steady memory ({})",
            stats.memory
        );

        // Re-run the same continuation under a memory limit one byte below its
        // admitted peak; it must refuse the incremental continuation cleanly (or
        // fall back to a cold run whose peak stays within the limit).
        let mut sat2 = Saturation::new();
        sat2.horn_lower = true;
        sat2.skip_dl = true;
        sat2.run(
            &before,
            None,
            0,
            &limits,
            &std::sync::Arc::new(AtomicUsize::new(0)),
            &mut 0usize,
            false,
            AttemptProvenance::Ineligible,
        )
        .unwrap();
        let cap = peak_unbounded.saturating_sub(1);
        let tight_limits = Limits {
            threads: 1,
            max_memory: Some(cap),
            ..Limits::default()
        };
        match sat2.run(
            &after,
            Some(changes),
            0,
            &tight_limits,
            &std::sync::Arc::new(AtomicUsize::new(0)),
            &mut 0usize,
            false,
            AttemptProvenance::Ineligible,
        ) {
            Err(Error::Memory { .. }) => {}
            Ok((_, _, tight_stats)) => {
                assert!(
                    !tight_stats.incremental,
                    "incremental continuation must refuse below its admitted peak"
                );
                assert!(tight_stats.peak_memory <= cap);
            }
            Err(e) => panic!("unexpected error: {e:?}"),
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

    #[test]
    fn review_sparse_rebase_replaces_shared_lists_even_without_bitmap() {
        let mut text = String::from(
            "SubClassOf(:A ObjectSomeValuesFrom(:p :B))
             SubClassOf(:A ObjectAllValuesFrom(:p :C))
             SubClassOf(ObjectIntersectionOf(:B :C) :Both)
             SubClassOf(ObjectSomeValuesFrom(:p :Both) :Old)
             SubClassOf(:Root ObjectSomeValuesFrom(:r0 :F)) ",
        );
        for j in 0..index::SHARED_EXIST {
            text.push_str(&format!(
                "SubClassOf(ObjectSomeValuesFrom(:r{j} :F) :Q{j}) "
            ));
        }
        let initial = ontology(&text);
        let more = ontology(
            "SubClassOf(:Both :Fresh) SubClassOf(ObjectSomeValuesFrom(:p :Fresh) :Conclusion)",
        );
        let before: Vec<_> = initial.iter().map(|a| &a.kind).collect();
        let after: Vec<_> = before
            .iter()
            .copied()
            .chain(more.iter().map(|a| &a.kind))
            .collect();
        for deny in [false, true] {
            let limits = Limits {
                threads: 4,
                horn_memory: Some(128 << 20),
                max_memory: Some(128 << 20),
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
            let dynamic = sat.dynamic.as_ref().unwrap();
            let base = dynamic.base();
            assert!(dynamic.len() > 0);
            let f = sat.met_class_ex(class("F").as_str()).unwrap();
            let old = sat.index.as_ref().unwrap().shared_exist(f).unwrap().clone();
            let reads = |sat: &Saturation, list: &_| {
                sat.ctx[f as usize]
                    .get()
                    .unwrap()
                    .st
                    .lock()
                    .props
                    .reads(list)
            };
            assert!(reads(&sat, &old));
            diff_horn::DENY_BITMAP.set(deny);
            diff_horn::REPLAY_ROWS.set(0);
            let changes = Changes {
                added: &after[before.len()..],
                removed: &[],
            };
            let (ok, tax, stats) = session
                .exact(&mut sat, &after, Some(changes), 0, true)
                .unwrap()
                .unwrap();
            assert!(ok && stats.incremental);
            assert!(!diff_horn::DENY_BITMAP.get());
            let dynamic = sat.dynamic.as_ref().unwrap();
            assert!(dynamic.base() > base);
            let replay = diff_horn::REPLAY_ROWS.get();
            assert!(replay > 0);
            assert_eq!(replay >= MIN_CLASSES, deny);
            let new = sat.index.as_ref().unwrap().shared_exist(f).unwrap();
            assert!(!std::sync::Arc::ptr_eq(&old, new));
            assert!(reads(&sat, new) && !reads(&sat, &old));
            let (_, cold, _) = session
                .exact(&mut Saturation::new(), &after, None, 0, true)
                .unwrap()
                .unwrap();
            assert!(tax.is_subclass(&class("A"), &class("Conclusion")));
            assert_eq!(tax.nodes(), cold.nodes());
        }
    }

    #[test]
    fn bounded_growth_is_sparse_and_matches_two_cold_rounds() {
        let mut initial = ontology(
            "SubClassOf(:A ObjectSomeValuesFrom(:p :B))
             SubClassOf(:A ObjectAllValuesFrom(:p :C))
             SubClassOf(:B :D) SubClassOf(:E :A)
             Declaration(Class(:H)) Declaration(Class(:K)) ClassAssertion(:E :i)",
        );
        for i in 0..2 * MIN_CLASSES {
            initial.push(Axiom::sub_class_of(class(&format!("X{i}")), class("Y")));
        }
        let extra = [
            Axiom::sub_class_of(class("A"), class("H")).kind,
            Axiom::sub_class_of(class("H"), class("K")).kind,
        ];
        let before: Vec<_> = initial.iter().map(|a| &a.kind).collect();
        let mut reference = None;
        for threads in [1, 4, 8] {
            let cap = 128 << 20;
            let limits = Limits {
                threads,
                horn_memory: Some(cap),
                ..Limits::default()
            };
            let session = Session {
                limits: &limits,
                admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
                held: 0,
                peak: Cell::new(0),
                defer: Cell::new(false),
            };
            let accept = |n| session.accept(n);
            let meter = Meter::new(Some(&accept));
            let s = Scratch {
                meter: &meter,
                limits: &limits,
                work: Cell::new(0),
            };
            let mut sat = Saturation::new();
            sat.horn_lower = true;
            let (_, _, stats) = bounded(&session, |inner| {
                inner.exact(&mut sat, &before, None, 0, true)
            })
            .unwrap()
            .unwrap();
            let mut held = Held::new(&meter);
            let state = stats.memory - stats.taxonomy_memory + size_of::<Saturation>();
            held.grow(state, &s).unwrap();
            let mut low = Live { sat, held };
            for i in 0..2 {
                assert!(eligible(&low, &s, meter.mark()));
                diff_horn::REPLAY_ROWS.with(|v| v.set(0));
                let (next, ok, tax, stats, _) =
                    extend(low, &before, &extra[..i], &extra[i..=i], &session, 0, &s)
                        .unwrap()
                        .unwrap();
                assert!(ok && stats.incremental);
                assert!(diff_horn::REPLAY_ROWS.with(|v| (1..MIN_CLASSES).contains(&v.get())));
                assert_eq!(stats.cleared, 0);
                assert!(stats.peak_memory <= cap);
                let all = before
                    .iter()
                    .copied()
                    .chain(&extra[..=i])
                    .collect::<Vec<_>>();
                let (_, cold, _) = session
                    .exact(&mut Saturation::new(), &all, None, 0, true)
                    .unwrap()
                    .unwrap();
                assert_eq!(tax.nodes(), cold.nodes());
                assert!(tax.is_subclass(&class("E"), &class(if i == 0 { "H" } else { "K" })));
                if i == 1 {
                    assert_eq!(
                        reference.get_or_insert_with(|| tax.nodes().to_vec()),
                        tax.nodes()
                    );
                }
                low = next;
            }
            let peak = meter.mark() + low.sat.index.as_ref().unwrap().bytes();
            for delta in [0, 1] {
                let tight = Limits {
                    horn_memory: Some(peak - delta),
                    ..limits.clone()
                };
                let check = Scratch {
                    meter: &meter,
                    limits: &tight,
                    work: Cell::new(0),
                };
                assert_eq!(eligible(&low, &check, meter.mark()), delta == 0);
            }
            // A shared pool may refuse even when the local limit fits.
            // Deliberately start this grant with no credit.
            let refused = Limits {
                charge: Some(std::sync::Arc::new(|_| false)),
                ..limits.clone()
            };
            let denied = Session {
                limits: &refused,
                admitted: &std::sync::Arc::new(AtomicUsize::new(0)),
                held: 0,
                peak: Cell::new(0),
                defer: Cell::new(false),
            };
            let check = Scratch {
                meter: &meter,
                limits: &refused,
                work: Cell::new(0),
            };
            assert!(
                extend(low, &before, &extra, &[], &denied, 0, &check)
                    .unwrap()
                    .is_none()
            );
            assert_eq!(meter.mark(), 0);
            let all = before.iter().copied().chain(&extra).collect::<Vec<_>>();
            let (_, tax, stats) = session
                .exact(&mut Saturation::new(), &all, None, 0, true)
                .unwrap()
                .unwrap();
            assert!(!stats.incremental);
            assert_eq!(tax.nodes(), reference.as_ref().unwrap());
        }
    }

    #[test]
    fn stopped_workers_cannot_publish_partial_rows() {
        for threads in [1, 4, 8] {
            let calls = AtomicUsize::new(0);
            let mut rows = vec![0; 8192];
            let limits = Limits {
                threads,
                cancelled: Some(std::sync::Arc::new(move || {
                    calls.fetch_add(1, Ordering::Relaxed) == 2
                })),
                ..Limits::default()
            };
            let fill = |_: usize, v: &mut i32| {
                *v = 1;
                Ok(())
            };
            assert!(matches!(
                fill_rows(&mut rows, &limits, 256, fill),
                Err(Error::Cancelled)
            ));
            let expired = Limits {
                threads,
                deadline: Some(std::time::Instant::now()),
                ..Limits::default()
            };
            assert!(matches!(
                fill_rows(&mut rows, &expired, 256, fill),
                Err(Error::Timeout)
            ));
        }
    }

    #[test]
    fn type_ranges_match_the_serial_walk_with_equivalent_classes() {
        let mut body = String::from("EquivalentClasses(:A :B) SubClassOf(:B :C) ");
        for i in 0..2 * MIN_AXIOMS {
            body.push_str(&format!("ClassAssertion(:A :i{i}) "));
        }
        let input = ontology(&body);
        let rows: Vec<_> = input.iter().map(|a| &a.kind).collect();
        let mut names: Vec<_> = rows
            .iter()
            .filter_map(|a| match a {
                K::ClassAssertion(_, Individual::Named(i)) => Some(i),
                _ => None,
            })
            .collect();
        names.sort_unstable();
        let (out, sat) = super::super::tests::classify(&rows, &Limits::default());
        let mut expected = None;
        for threads in [1, 4, 8] {
            let limits = Limits {
                threads,
                ..Limits::default()
            };
            let meter = Meter::new(None);
            let s = Scratch {
                meter: &meter,
                limits: &limits,
                work: Cell::new(0),
            };
            let pairs = types_fast(&sat, &out.taxonomy, &names, false, &s)
                .unwrap()
                .unwrap();
            assert_eq!(pairs.len(), 3 * names.len());
            assert_eq!(meter.mark(), vec_bytes(&pairs));
            assert_eq!(expected.get_or_insert_with(|| pairs.clone()), &pairs);
        }
    }

    #[test]
    fn wide_leaf_merges_match_the_depth_first_closure() {
        let mut axioms = ontology("SubClassOf(:Left :Root) SubClassOf(:Right :Root)");
        for i in 0..2 * MIN_CLASSES {
            for parent in ["Left", "Right"] {
                axioms.push(Axiom::sub_class_of(
                    class(&format!("Leaf{i}")),
                    class(parent),
                ));
            }
        }
        let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
        let tax = super::super::tests::classify(&rows, &Limits::default())
            .0
            .taxonomy;
        let mut expected = None;
        for threads in [1, 4, 8] {
            let limits = Limits {
                threads,
                ..Limits::default()
            };
            let meter = Meter::new(None);
            let s = Scratch {
                meter: &meter,
                limits: &limits,
                work: Cell::new(0),
            };
            let closed = closure(&tax, true, &s).unwrap().unwrap();
            let result = (0..tax.nodes().len())
                .map(|i| closed.above[i].to_vec())
                .collect::<Vec<_>>();
            assert_eq!(expected.get_or_insert_with(|| result.clone()), &result);
        }
    }
}
