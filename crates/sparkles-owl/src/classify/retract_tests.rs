//! A kept OWL 2 EL run whose edit removes axioms clears the contexts that lost a fact and
//! no others, and answers as a fresh run does (roadmap item 1365, [`retract`]).

use super::*;

fn axioms(body: &str) -> Vec<Axiom> {
    crate::ofn_read::parse(&format!("Prefix(:=<urn:retract:>)\nOntology(\n{body}\n)"))
        .expect("test ontology")
        .axioms
}

fn limits(threads: usize) -> Limits {
    Limits {
        threads,
        ..Limits::default()
    }
}

/// Removes `edit` from a classified ontology and returns it, comparing each answer with a
/// fresh run's, and gives the contexts that each of the two runs cleared.
fn there_and_back(base: &str, edit: &str) -> (usize, usize) {
    let (rest, edit) = (axioms(base), axioms(edit));
    let mut all = rest.clone();
    all.extend(edit.iter().cloned());
    let mut k = Classifier::of(&all);
    k.classify(&limits(1)).unwrap();
    k.remove(&edit);
    let without = k.classify(&limits(1)).unwrap();
    assert!(without.stats.incremental, "{:?}", without.stats);
    let fresh = Classifier::of(&rest).classify(&limits(1)).unwrap();
    assert_eq!(without.taxonomy, fresh.taxonomy, "after the removal");
    k.add(&edit);
    let with = k.classify(&limits(1)).unwrap();
    let fresh = Classifier::of(&all).classify(&limits(1)).unwrap();
    assert_eq!(with.taxonomy, fresh.taxonomy, "after the return");
    (without.stats.cleared, with.stats.cleared)
}

/// Removing a definition keeps the contexts below its genus, which hold a part of its
/// left side and lose nothing.
#[test]
fn a_removed_definition_keeps_the_contexts_below_its_genus() {
    let base: String = (0..200)
        .map(|i| format!("SubClassOf(:G{i} :Genus)\n"))
        .collect();
    let (cleared, _) = there_and_back(
        &format!("{base}SubClassOf(:X :Genus)\nSubClassOf(:X ObjectSomeValuesFrom(:r :F))"),
        "EquivalentClasses(:D ObjectIntersectionOf(:Genus ObjectSomeValuesFrom(:r :F)))",
    );
    // `D` and `X`, and the context of the definition's restriction at most
    assert!((2..=4).contains(&cleared), "{cleared}");
}

/// A removed axiom takes nothing from the contexts that derive its conclusion from their
/// roots in another way, and a cycle of subsumptions is no such way.
#[test]
fn a_redundant_axiom_clears_nothing() {
    let below: String = (0..200)
        .map(|i| format!("SubClassOf(:B{i} :Mid)\n"))
        .collect();
    let (cleared, _) = there_and_back(
        &format!("{below}SubClassOf(:Mid :Up)\nSubClassOf(:Up :Root)"),
        "SubClassOf(:Mid :Root)",
    );
    assert_eq!(cleared, 0);
    let (cleared, _) = there_and_back(
        &format!("{below}SubClassOf(:Up :Root)\nSubClassOf(:Root :Up)"),
        "SubClassOf(:Mid :Root)",
    );
    assert!(cleared > 200, "{cleared}");
}

/// A context keeps its link into a cleared one, which is sent the link again and
/// propagates to the source what it derives as it starts again.
#[test]
fn a_kept_source_takes_what_its_cleared_successor_derives() {
    let base = "SubClassOf(:A ObjectSomeValuesFrom(:r :B))
        SubClassOf(ObjectSomeValuesFrom(:r :C) :D)";
    let rest = axioms(&format!("{base}\nSubClassOf(:B :Old)"));
    let mut k = Classifier::of(&rest);
    k.classify(&limits(1)).unwrap();
    // `B` loses `Old`, which nothing reads through the link, and gains `C`
    k.remove(&axioms("SubClassOf(:B :Old)"));
    k.add(&axioms("SubClassOf(:B :C)"));
    let out = k.classify(&limits(1)).unwrap();
    assert!(out.stats.incremental);
    let after = axioms(&format!("{base}\nSubClassOf(:B :C)"));
    let fresh = Classifier::of(&after).classify(&limits(1)).unwrap();
    assert_eq!(out.taxonomy, fresh.taxonomy);
    let c = |s: &str| Class::new(format!("urn:retract:{s}"));
    assert!(out.taxonomy.is_subclass(&c("A"), &c("D")));
}

/// Each rule by which a removed axiom takes a fact away.
#[test]
fn a_removal_follows_every_rule() {
    for (name, base, edit) in [
        (
            "transitive role",
            "TransitiveObjectProperty(:r)
             SubClassOf(:A ObjectSomeValuesFrom(:r :B))
             SubClassOf(:C ObjectSomeValuesFrom(:r :D))
             SubClassOf(ObjectSomeValuesFrom(:r :D) :Q)",
            "SubClassOf(:B ObjectSomeValuesFrom(:r :C))",
        ),
        (
            "first link of a chain",
            "SubObjectPropertyOf(ObjectPropertyChain(:r :s) :t)
             SubClassOf(:B ObjectSomeValuesFrom(:s :C))
             SubClassOf(ObjectSomeValuesFrom(:t :C) :Q)
             SubClassOf(:Z :A)",
            "SubClassOf(:A ObjectSomeValuesFrom(:r :B))",
        ),
        (
            "second link of a chain",
            "SubObjectPropertyOf(ObjectPropertyChain(:r :s) :t)
             SubObjectPropertyOf(ObjectPropertyChain(:t :u) :v)
             SubClassOf(:A ObjectSomeValuesFrom(:r :B))
             SubClassOf(:C ObjectSomeValuesFrom(:u :E))
             SubClassOf(ObjectSomeValuesFrom(:v :E) :Q)",
            "SubClassOf(:B ObjectSomeValuesFrom(:s :C))",
        ),
        (
            "range",
            "ObjectPropertyRange(:r :R)
             SubClassOf(ObjectIntersectionOf(:R :B) :M)
             SubClassOf(ObjectSomeValuesFrom(:r :M) :Q)",
            "SubClassOf(:A ObjectSomeValuesFrom(:r :B))",
        ),
        (
            "reflexive role with a range",
            "ReflexiveObjectProperty(:r)
             ObjectPropertyRange(:r :R)
             SubClassOf(ObjectSomeValuesFrom(:r :B) :Q)",
            "SubClassOf(:A :B)",
        ),
        (
            "unsatisfiable successor",
            "SubClassOf(:A ObjectSomeValuesFrom(:r :B))
             SubClassOf(:Z :A) SubClassOf(:B :C) SubClassOf(:B :D)",
            "DisjointClasses(:C :D)",
        ),
        (
            "member of a set",
            "DisjointClasses(:C :D :E) SubClassOf(:B :C) SubClassOf(:A :B)",
            "SubClassOf(:B :E)",
        ),
        (
            "cycle without support",
            "SubClassOf(:B :C) SubClassOf(:C :D) SubClassOf(:D :B)",
            "SubClassOf(:A :B)",
        ),
        (
            "another derivation",
            "SubClassOf(:A :B) SubClassOf(:B :D) SubClassOf(:C :D)",
            "SubClassOf(:A :C) SubClassOf(:D :E)",
        ),
        (
            "Thing",
            "SubClassOf(:A :B) SubClassOf(ObjectIntersectionOf(:A :T) :Q)",
            "SubClassOf(owl:Thing :T)",
        ),
        (
            "long chain",
            "TransitiveObjectProperty(:r) SubObjectPropertyOf(:s :r)
             SubClassOf(:A ObjectSomeValuesFrom(:s :B)) SubClassOf(:B ObjectSomeValuesFrom(:s :C))
             SubClassOf(:C ObjectSomeValuesFrom(:s :D)) SubClassOf(:D ObjectSomeValuesFrom(:r :E))
             SubClassOf(ObjectSomeValuesFrom(:r :F) :Q)",
            "SubClassOf(:E :F)",
        ),
    ] {
        eprintln!("{name}");
        there_and_back(base, edit);
    }
}

/// Runs the steps, each of which removes and adds axioms, and compares each answer with a
/// fresh run's.
fn steps(base: &str, edits: &[(&str, &str)]) {
    let mut held = axioms(base);
    let mut k = Classifier::of(&held);
    k.classify(&limits(1)).unwrap();
    for (n, (removed, added)) in edits.iter().enumerate() {
        let (removed, added) = (axioms(removed), axioms(added));
        k.remove(&removed);
        k.add(&added);
        held.retain(|a| !removed.contains(a));
        held.extend(added);
        let got = k.classify(&limits(1)).unwrap();
        assert!(got.stats.incremental, "step {n}: {:?}", got.stats);
        let want = Classifier::of(&held).classify(&limits(1)).unwrap();
        assert_eq!(got.taxonomy, want.taxonomy, "step {n}");
    }
}

/// An unsatisfiable context keeps no fact on a derivation that it did not make. `X` is
/// unsatisfiable by `P` before it reaches `Q`, whose own way to `P` would otherwise
/// keep it so, and the last removal takes that way.
#[test]
fn an_unsatisfiable_context_keeps_nothing_on_an_unseen_derivation() {
    let far: String = (0..40)
        .map(|i| format!("SubClassOf(:L{i} :L{})\n", i + 1))
        .collect();
    steps(
        &format!(
            "{far}DisjointClasses(:P :N) SubClassOf(:X :N) SubClassOf(:X :P)
             SubClassOf(:X :L0) SubClassOf(:L40 :Q) SubClassOf(:Y :X)"
        ),
        &[
            ("SubClassOf(:X :P)", "SubClassOf(:Q :P)"),
            ("SubClassOf(:X :L0)", ""),
        ],
    );
}

/// What a context took from the propagations of another is found again after the index
/// dropped the restriction and an edit cleared the context that gave it.
#[test]
fn a_restriction_out_of_the_index_goes_with_its_support() {
    steps(
        "SubClassOf(:A ObjectSomeValuesFrom(:r :B)) SubClassOf(:B :C) SubClassOf(:B :E)
         SubClassOf(ObjectSomeValuesFrom(:r :C) :Q)",
        &[
            // `A` keeps the restriction, which has no rule now
            ("SubClassOf(ObjectSomeValuesFrom(:r :C) :Q)", ""),
            // `B` starts again and no longer propagates it
            ("SubClassOf(:B :E)", ""),
            ("SubClassOf(:B :C)", ""),
            ("", "SubClassOf(ObjectSomeValuesFrom(:r :C) :Q)"),
        ],
    );
}

/// xorshift, so that a failing seed replays
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as usize % n
    }
}

fn concept(rng: &mut Rng, classes: usize, depth: usize) -> String {
    match rng.below(if depth == 0 { 1 } else { 5 }) {
        3 => format!(
            "ObjectIntersectionOf({} {})",
            concept(rng, classes, depth - 1),
            concept(rng, classes, depth - 1)
        ),
        4 => format!(
            "ObjectSomeValuesFrom(:r{} {})",
            rng.below(4),
            concept(rng, classes, depth - 1)
        ),
        _ if rng.below(60) == 0 => "owl:Thing".into(),
        _ => format!(":C{}", rng.below(classes)),
    }
}

/// Classifies each step's axioms on one classifier and compares each answer with a fresh
/// run's. Gives the runs that kept contexts and cleared some, or the first step whose
/// answer differs.
fn replay(
    roles: &[Axiom],
    pool: &[Axiom],
    steps: &[Vec<bool>],
    threads: usize,
) -> Result<usize, usize> {
    let of = |held: &[bool]| -> Vec<Axiom> {
        roles
            .iter()
            .chain(pool.iter().zip(held).filter(|(_, h)| **h).map(|(a, _)| a))
            .cloned()
            .collect()
    };
    let mut k = Classifier::of(&of(&steps[0]));
    k.classify(&limits(threads)).unwrap();
    let mut kept = 0;
    for (step, pair) in steps.windows(2).enumerate() {
        let changed = |on: bool| {
            pool.iter()
                .enumerate()
                .filter(move |&(i, _)| pair[0][i] != pair[1][i] && pair[1][i] == on)
                .map(|(_, a)| a)
        };
        k.remove(changed(false));
        k.add(changed(true));
        let got = k.classify(&limits(threads)).unwrap();
        kept += usize::from(got.stats.incremental && got.stats.cleared > 0);
        let want = Classifier::of(&of(&pair[1])).classify(&limits(1)).unwrap();
        if got.taxonomy != want.taxonomy {
            return Err(step);
        }
    }
    Ok(kept)
}

/// Drops steps and axioms from a failing case while it fails.
fn shrink(
    roles: &[Axiom],
    mut pool: Vec<Axiom>,
    mut steps: Vec<Vec<bool>>,
    threads: usize,
) -> (Vec<Axiom>, Vec<Vec<bool>>) {
    let fails = |pool: &[Axiom], steps: &[Vec<bool>]| {
        steps.len() > 1 && (0..3).any(|_| replay(roles, pool, steps, threads).is_err())
    };
    loop {
        let size = (pool.len(), steps.len());
        for at in (0..steps.len()).rev() {
            let mut fewer = steps.clone();
            fewer.remove(at);
            if fails(&pool, &fewer) {
                steps = fewer;
            }
        }
        for at in (0..pool.len()).rev() {
            let (mut p, mut s) = (pool.clone(), steps.clone());
            p.remove(at);
            s.iter_mut().for_each(|h| {
                h.remove(at);
            });
            if fails(&p, &s) {
                (pool, steps) = (p, s);
            }
        }
        if size == (pool.len(), steps.len()) {
            return (pool, steps);
        }
    }
}

/// Sequences of random batches over random role boxes: each edit removes and adds
/// several axioms, some of which come back later over what earlier edits left in the kept
/// contexts, and each answer is a fresh run's.
#[test]
fn random_batches_answer_as_fresh_runs() {
    let seeds = std::env::var("RETRACT_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(150u64);
    let mut kept = 0;
    for seed in 1..=seeds {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let classes = 6 + rng.below(14);
        let mut roles = String::new();
        for (n, axiom) in [
            "TransitiveObjectProperty(:r0)",
            "SubObjectPropertyOf(:r1 :r0)",
            "SubObjectPropertyOf(ObjectPropertyChain(:r1 :r2) :r3)",
            "SubObjectPropertyOf(ObjectPropertyChain(:r3 :r2) :r3)",
            "SubObjectPropertyOf(ObjectPropertyChain(:r2 :r3) :r1)",
            "ObjectPropertyRange(:r2 :C0)",
            "ObjectPropertyRange(:r0 :C1)",
            "ReflexiveObjectProperty(:r3)",
            "ReflexiveObjectProperty(:r0)",
        ]
        .into_iter()
        .enumerate()
        {
            if rng.below(if n < 7 { 2 } else { 6 }) == 0 {
                roles.push_str(axiom);
                roles.push('\n');
            }
        }
        let mut body = String::new();
        for _ in 0..classes * 3 {
            let (a, b) = (concept(&mut rng, classes, 2), concept(&mut rng, classes, 2));
            body.push_str(&match rng.below(12) {
                0 | 1 => format!("EquivalentClasses(:C{} {b})\n", rng.below(classes)),
                2 => format!(
                    "DisjointClasses(:C{} :C{})\n",
                    rng.below(classes),
                    rng.below(classes)
                ),
                3 => format!("ObjectPropertyDomain(:r{} {b})\n", rng.below(4)),
                4 | 5 => format!("SubClassOf({a} {b})\n"),
                _ => format!("SubClassOf(:C{} {b})\n", rng.below(classes)),
            });
        }
        // the ontology would be all but unsatisfiable with a set over one class twice
        let pool = axioms(&body);
        let roles = axioms(&roles);
        let mut held: Vec<bool> = pool.iter().map(|_| rng.below(4) != 0).collect();
        // the axioms of the pool held at each step
        let mut steps = vec![held.clone()];
        for step in 0..10 {
            for _ in 0..1 + rng.below(6) {
                let at = rng.below(pool.len());
                // removals, then both, then additions, so that what an edit leaves in the
                // kept contexts meets each kind of the next
                held[at] = match step % 3 {
                    0 => false,
                    1 => !held[at],
                    _ => true,
                };
            }
            steps.push(held.clone());
        }
        let threads = 1 + 3 * (seed as usize % 2);
        match replay(&roles, &pool, &steps, threads) {
            Ok(n) => kept += n,
            Err(step) => {
                let (pool, steps) = shrink(&roles, pool, steps, threads);
                let text: Vec<String> = pool.iter().map(|a| format!("{:?}", a.kind)).collect();
                panic!(
                    "seed {seed} step {step}, shrunk to\nroles {:#?}\npool {text:#?}\nsteps {steps:?}",
                    roles.iter().map(|a| &a.kind).collect::<Vec<_>>()
                );
            }
        }
    }
    assert!(kept as u64 > seeds, "too few kept runs: {kept}");
}

fn kinds(axioms: &[Axiom]) -> Vec<&AxiomKind> {
    axioms.iter().map(|a| &a.kind).collect()
}

/// The audit of the invalidation of a run that removes `edit` from `rest` and `edit`, and
/// whether the walk covers the index it leaves. The answer must be a fresh run's.
fn audited_removal(rest: &str, edit: &str) -> (Option<scratch_audit::Audit>, bool) {
    let (rest, edit) = (axioms(rest), axioms(edit));
    let mut all = rest.clone();
    all.extend(edit.iter().cloned());
    let mut sat = Saturation::new();
    sat.classify(&kinds(&all), None, &limits(1)).unwrap();
    scratch_audit::take();
    let changes = Changes {
        added: &[],
        removed: &kinds(&edit),
    };
    let got = sat
        .classify(&kinds(&rest), Some(changes), &limits(1))
        .unwrap();
    assert!(got.stats.incremental, "{:?}", got.stats);
    let want = Saturation::new()
        .classify(&kinds(&rest), None, &limits(1))
        .unwrap();
    assert_eq!(got.taxonomy, want.taxonomy);
    let free = limits(1);
    let ix = sat.index.as_ref().expect("a completed run");
    let covered = retract::supported(ix, &mut retract::Work::new(&free)).unwrap();
    (scratch_audit::take(), covered)
}

/// Data restrictions that stay on the lattice of the EL rules, without the datatype
/// checker, keep the coarse invalidation, also when the edit names only classes.
#[test]
fn data_on_the_lattice_keeps_the_coarse_invalidation() {
    let base = "SubClassOf(:A :B) SubClassOf(:B :C) SubClassOf(:D :C)
        SubClassOf(:B ObjectSomeValuesFrom(:r :D))";
    let edit = "SubClassOf(:A :E)";
    let (audit, covered) = audited_removal(base, edit);
    assert!(covered);
    assert!(audit.expect("the run invalidates by its premises").narrow);
    for data in [
        "SubClassOf(:B DataSomeValuesFrom(:d xsd:integer))
         SubClassOf(DataSomeValuesFrom(:d xsd:integer) :HasD)",
        "SubClassOf(:B DataHasValue(:d \"1\"^^xsd:integer))",
    ] {
        let data = data.replace("xsd:integer", "<http://www.w3.org/2001/XMLSchema#integer>");
        let (audit, covered) = audited_removal(&format!("{base}\n{data}"), edit);
        assert!(!covered, "{data}");
        assert!(
            !audit.expect("the run invalidates by its premises").narrow,
            "{data}"
        );
    }
}

/// More entries than the invalidation reads between two polls.
const MANY: usize = POLL_INVALIDATE + 1000;

/// An ontology and an edit whose removal reads more than [`POLL_INVALIDATE`] entries
/// within the scan at one place, so that a poll falls due there wherever the count stood
/// before it. The loops around the scan do not poll at that place, and where a scan does
/// not need as many expressions they also run over fewer entries than that.
fn wide(at: retract::probe::At) -> (String, String) {
    use retract::probe::At;
    let each = |n: usize, f: &dyn Fn(usize) -> String| -> String { (0..n).map(f).collect() };
    match at {
        // the told superclasses of `X`, which the edit's axiom is looked up in and the
        // root of `X` derives
        At::Told | At::Closure | At::Candidates | At::Sorted => (
            each(MANY, &|i| format!("SubClassOf(:X :C{i})\n")),
            "SubClassOf(:X :Gone)".into(),
        ),
        // the object roles, none of which has a data range
        At::Ranges => (
            each(MANY, &|i| format!("SubObjectPropertyOf(:r{i} :top)\n")),
            "SubClassOf(:A :Gone)".into(),
        ),
        // more than a quarter as many left sides as `X` has subsumers, none of which is
        // one, so that all the subsumers of `X` are read. The other contexts hold short
        // lists, whose reads are not at this place
        At::Removed | At::Subsumers => (
            each(MANY, &|i| format!("SubClassOf(:X :C{i})\n")),
            each(MANY / 4 + 200, &|i| format!("SubClassOf(:L{i} :Gone{i})\n")),
        ),
        // the links out of `M` that the lost link into it composes with, each by two
        // rows, whose targets go through the composition's scratch
        At::Walk | At::Compose => (
            format!(
                "SubObjectPropertyOf(:r :r1) SubObjectPropertyOf(:r :r2)
                 SubObjectPropertyOf(ObjectPropertyChain(:r1 :s) :t1)
                 SubObjectPropertyOf(ObjectPropertyChain(:r2 :s) :t2)
                 SubClassOf(ObjectSomeValuesFrom(:t1 :N0) :Q1)
                 SubClassOf(ObjectSomeValuesFrom(:t2 :N1) :Q2)
                 {}",
                each(1500, &|i| format!(
                    "SubClassOf(:M ObjectSomeValuesFrom(:s :N{i}))\n"
                ))
            ),
            "SubClassOf(:A ObjectSomeValuesFrom(:r :M))".into(),
        ),
        // `Y` links to `M` by a thousand roles and `A` loses its links by a hundred of
        // them, whose places add up to 5,050 at least and about 50,000 as they fall
        At::Buckets => (
            format!(
                "SubClassOf(ObjectSomeValuesFrom(:top :M) :Q)
                 {}",
                each(1000, &|i| format!(
                    "SubObjectPropertyOf(:r{i} :top)
                     SubClassOf(:Y ObjectSomeValuesFrom(:r{i} :M))\n"
                ))
            ),
            each(100, &|i| {
                format!("SubClassOf(:A ObjectSomeValuesFrom(:r{} :M))\n", 10 * i)
            }),
        ),
        // a hundred sources that keep their links by sixty roles into the cleared `M`
        At::Reseed | At::Sources => (
            format!(
                "SubClassOf(ObjectSomeValuesFrom(:r :C) :D)
                 {}{}",
                each(60, &|j| format!("SubObjectPropertyOf(:r{j} :r)\n")),
                each(6000, &|i| format!(
                    "SubClassOf(:A{} ObjectSomeValuesFrom(:r{} :M))\n",
                    i / 60,
                    i % 60
                ))
            ),
            "SubClassOf(:M :Old)".into(),
        ),
        At::Idle => unreachable!("no place of the invalidation"),
    }
}

/// Classifies the ontology, runs its removal by `stopped`, which stops the run, and
/// checks that the classifier then answers as a fresh one does, also after a later edit.
fn recovers(at: retract::probe::At, stopped: impl FnOnce(&mut Classifier)) {
    let (rest, edit) = wide(at);
    let (rest, edit) = (axioms(&rest), axioms(&edit));
    let mut all = rest.clone();
    all.extend(edit.iter().cloned());
    let mut k = Classifier::of(&all);
    k.classify(&limits(1)).unwrap();
    k.remove(&edit);
    stopped(&mut k);
    let got = k.classify(&limits(1)).unwrap();
    let fresh = Classifier::of(&rest).classify(&limits(1)).unwrap();
    assert_eq!(got.taxonomy, fresh.taxonomy, "{at:?}: after the stop");
    k.add(&edit);
    let got = k.classify(&limits(1)).unwrap();
    let fresh = Classifier::of(&all).classify(&limits(1)).unwrap();
    assert_eq!(got.taxonomy, fresh.taxonomy, "{at:?}: after the return");
}

/// Each scan that can be long polls as it reads, so that a cancellation inside it stops
/// the run, and the next run starts again. A poll of a loop around the scan does not
/// count, since the place is the scan's alone.
#[test]
fn a_cancellation_inside_a_scan_starts_the_next_run_again() {
    use retract::probe::{At, at as place};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    for at in [
        At::Ranges,
        At::Told,
        At::Removed,
        At::Subsumers,
        At::Closure,
        At::Candidates,
        At::Sorted,
        At::Buckets,
        At::Compose,
        At::Sources,
    ] {
        recovers(at, |k| {
            let hit = Arc::new(AtomicBool::new(false));
            let seen = hit.clone();
            let stop = Limits {
                cancelled: Some(Arc::new(move || {
                    let here = place() == at;
                    if here {
                        seen.store(true, Ordering::Relaxed);
                    }
                    here
                })),
                ..limits(1)
            };
            let r = k.classify(&stop);
            assert!(hit.load(Ordering::Relaxed), "{at:?}: no poll there");
            assert!(matches!(r, Err(Error::Cancelled)), "{at:?}");
        });
    }
}

/// An admission that the budget refuses at any place of the walk leaves no part of it in
/// a later answer, whether this run starts again by itself or the next one does.
#[test]
fn a_refused_admission_inside_the_walk_starts_again() {
    use retract::probe::{At, refuse, refused};
    for at in [At::Walk, At::Closure, At::Compose, At::Reseed] {
        recovers(at, |k| {
            refuse(at);
            let r = k.classify(&limits(1));
            assert!(refused(), "{at:?}: no admission there");
            match r {
                Ok(out) => assert!(!out.stats.incremental, "{at:?}"),
                Err(e) => assert!(matches!(e, Error::Memory { .. }), "{at:?}: {e:?}"),
            }
        });
    }
}

fn scratch(limits: &Limits) -> Scratch<'_> {
    Scratch {
        limits,
        held: 0,
        peak: 0,
        lists: 0,
    }
}

/// The entries counted past the threshold go to the next poll.
#[test]
fn the_count_of_work_carries_over_a_poll() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let polls = Arc::new(AtomicUsize::new(0));
    let seen = polls.clone();
    let counted = Limits {
        cancelled: Some(Arc::new(move || {
            seen.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..limits(1)
    };
    let mut work = retract::Work::new(&counted);
    let each = POLL_INVALIDATE / 2 + 1;
    for _ in 0..POLL_INVALIDATE {
        work.tick(each).unwrap();
    }
    assert_eq!(polls.load(Ordering::Relaxed), each);
}

/// A composition over several rows admits its scratch before it grows, counts it among
/// the lists, and polls.
#[test]
fn a_composition_admits_its_scratch() {
    use super::index::CompScratch;
    let all = axioms(
        "SubObjectPropertyOf(:r :r1) SubObjectPropertyOf(:r :r2)
         SubObjectPropertyOf(ObjectPropertyChain(:r1 :s) :t1)
         SubObjectPropertyOf(ObjectPropertyChain(:r2 :s) :t2)
         SubClassOf(:A ObjectSomeValuesFrom(:r :M))
         SubClassOf(:M ObjectSomeValuesFrom(:s :N))
         SubClassOf(ObjectSomeValuesFrom(:t1 :N) :Q1)
         SubClassOf(ObjectSomeValuesFrom(:t2 :N) :Q2)",
    );
    let mut sat = Saturation::new();
    sat.classify(&kinds(&all), None, &limits(1)).unwrap();
    let roles = &sat.index.as_ref().expect("a completed run").roles;
    let free = limits(1);
    let mut several = 0;
    for r1 in 0..roles.sup.len() as index::Role {
        for r2 in 0..roles.sup.len() as index::Role {
            let mut budget = scratch(&free);
            let mut comp = CompScratch::default();
            let mut work = retract::Work::new(&free);
            let n = retract::compose(roles, r1, r2, &mut comp, &mut budget, &mut work)
                .unwrap()
                .len();
            assert_eq!(comp.bytes(), budget.lists);
            assert_eq!(budget.held, budget.lists);
            if budget.lists == 0 {
                continue;
            }
            several += 1;
            assert!(n > 1, "two rows with different targets");
            // one byte short of the peak refuses, before the last buffer is made
            let tight = Limits {
                max_memory: Some(budget.peak - 1),
                ..limits(1)
            };
            let mut budget = scratch(&tight);
            let mut comp = CompScratch::default();
            let mut work = retract::Work::new(&tight);
            let r = retract::compose(roles, r1, r2, &mut comp, &mut budget, &mut work);
            assert!(matches!(r, Err(Error::Memory { .. })));
            assert!(comp.bytes() < budget.held);
            // and a poll that falls due inside it stops
            let stop = Limits {
                cancelled: Some(std::sync::Arc::new(|| {
                    retract::probe::at() == retract::probe::At::Compose
                })),
                ..limits(1)
            };
            let mut budget = scratch(&stop);
            let mut comp = CompScratch::default();
            let mut work = retract::Work::new(&stop);
            work.tick(POLL_INVALIDATE - 1).unwrap();
            let r = retract::compose(roles, r1, r2, &mut comp, &mut budget, &mut work);
            assert!(matches!(r, Err(Error::Cancelled)));
        }
    }
    assert!(several > 0, "no pair composes by several rows");
}

/// Both operands have long lists of intersections. Half the removed conclusions
/// still follow from the two operands together. The others really disappear.
#[test]
fn large_removal_probes_both_operands_and_recovers_after_a_stop() {
    use retract::probe::{At, at, refuse, refused};
    use std::fmt::Write;

    let mut base =
        String::from("SubClassOf(ObjectIntersectionOf(:G :H) :Kept)\nDeclaration(Class(:Lost))\n");
    for i in 0..512 {
        for operand in ["G", "H"] {
            writeln!(
                base,
                "SubClassOf(ObjectIntersectionOf(:{operand} :Other{i}) :Unused)"
            )
            .unwrap();
        }
    }
    let mut edit = String::new();
    for i in 0..2000 {
        // Enough inclusions to patch even a batch of 2,000. Each context has
        // few subsumers beside either operand's list of possible partners.
        for sup in ["G", "H", "P", "Q", "R", "S", "T", "U"] {
            writeln!(base, "SubClassOf(:C{i} :{sup})").unwrap();
        }
        let sup = if i % 2 == 0 { "Kept" } else { "Lost" };
        writeln!(edit, "SubClassOf(:C{i} :{sup})").unwrap();
    }
    let (base, edit) = (axioms(&base), axioms(&edit));
    let fresh = Classifier::of(&base).classify(&limits(1)).unwrap();
    let check = |got: &Classification| {
        assert_eq!(got.taxonomy, fresh.taxonomy);
        assert_eq!(got.consistent, fresh.consistent);
        assert_eq!(got.complete, fresh.complete);
        assert_eq!(got.incomplete, fresh.incomplete);
    };
    for threads in [1, 4, 8] {
        let mut kept = Classifier::of(base.iter().chain(&edit));
        let lim = limits(threads);
        let cold = kept.classify(&lim).unwrap();
        kept.remove(&edit);
        let got = kept.classify(&lim).unwrap();
        check(&got);
        assert!(got.stats.incremental);
        assert_eq!(got.stats.cleared, 1000);
        kept.add(&edit);
        assert_eq!(kept.classify(&lim).unwrap().taxonomy, cold.taxonomy);
        kept.remove(&edit);
        match threads {
            1 => {
                let stop = Limits {
                    deadline: Some(Instant::now()),
                    ..lim.clone()
                };
                assert!(matches!(kept.classify(&stop), Err(Error::Timeout)));
            }
            4 => {
                let stop = Limits {
                    cancelled: Some(std::sync::Arc::new(|| at() == At::Closure)),
                    ..lim.clone()
                };
                assert!(matches!(kept.classify(&stop), Err(Error::Cancelled)));
            }
            _ => {
                refuse(At::Closure);
                match kept.classify(&lim) {
                    Ok(restart) => {
                        assert!(!restart.stats.incremental);
                        check(&restart);
                    }
                    Err(e) => assert!(matches!(e, Error::Memory { .. })),
                }
                assert!(refused());
            }
        }
        check(&kept.classify(&lim).unwrap());
    }
}

/// The warm search follows descendants and equivalences across bitmap words.
/// Even targets of unrelated links stay out of the cleanup. A restriction that
/// survives on a cleared source must register again when its filler changes.
#[test]
fn a_warm_batch_only_revisits_affected_rows_and_link_targets() {
    let mut body = String::from(
        "SubClassOf(ObjectSomeValuesFrom(:r :New) :Result)
         SubClassOf(:A :Parent) EquivalentClasses(:A :Alias)
         SubClassOf(:A ObjectSomeValuesFrom(:r :Target))
         SubClassOf(:Target :Old)\n",
    );
    for i in 0..512 {
        body.push_str(&format!(
            "SubClassOf(:U{i} ObjectSomeValuesFrom(:r :V{i}))\n"
        ));
    }
    let base = axioms(&body);
    let added = axioms("SubClassOf(:Parent :Extra) SubClassOf(:U511 :Extra)");
    let mut k = Classifier::of(&base);
    k.classify(&limits(1)).unwrap();
    k.add(&added);
    k.classify(&limits(1)).unwrap();
    assert!(k.sat.retained_taxonomy.is_some());
    scratch_audit::take();
    k.remove(&added);
    let got = k.classify(&limits(1)).unwrap();
    let audit = scratch_audit::take().unwrap();
    assert!(audit.narrow && got.stats.incremental);
    assert_eq!(got.stats.cleared, 4);
    assert!(audit.visits.searched <= 6, "{audit:?}");
    assert_eq!(audit.visits.admitted, 4);
    assert_eq!(audit.visits.revisited, 6);
    assert_eq!(
        got.taxonomy,
        Classifier::of(&base).classify(&limits(1)).unwrap().taxonomy
    );

    let change = axioms("SubClassOf(:Target :New)");
    k.add(&change);
    let got = k.classify(&limits(1)).unwrap();
    let mut after = base;
    after.extend(change);
    let fresh = Classifier::of(&after).classify(&limits(1)).unwrap();
    assert_eq!(got.taxonomy, fresh.taxonomy);
    assert!(got.taxonomy.is_subclass(
        &Class::new("urn:retract:Alias"),
        &Class::new("urn:retract:Result")
    ));
}

/// Repeated additions and batch removals over disconnected components. Exercise
/// named bounds on either side, alternative derivations, bottom propagation,
/// shared link buckets and the fallback for chains and ranges.
#[test]
fn random_additions_then_batch_removals_match_fresh_hierarchies() {
    for seed in 1..=12u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let mut body = String::from(
            "DisjointClasses(:Yes :No)
             SubClassOf(ObjectSomeValuesFrom(:r :Yes) :Seen)
             SubClassOf(:Hub :Yes)\n",
        );
        match seed % 3 {
            1 => body.push_str("TransitiveObjectProperty(:r)\n"),
            2 => body.push_str("ObjectPropertyRange(:r :Range)\n"),
            _ => {}
        }
        let mut edits = String::new();
        for i in 0..96 {
            body.push_str(&format!(
                "SubClassOf(:D{i} :C{i}) SubClassOf(:C{i} :Yes)
                 SubClassOf(:S{i} ObjectSomeValuesFrom(:r :C{i}))\n"
            ));
            let edit = match rng.below(5) {
                0 => format!("SubClassOf(:C{i} :No)"),
                1 => format!("SubClassOf(:C{i} ObjectSomeValuesFrom(:r :Hub))"),
                2 => format!("SubClassOf(ObjectIntersectionOf(:C{i} :Yes) :P{i})"),
                3 => format!("EquivalentClasses(:P{i} :C{i})"),
                _ => format!("SubClassOf(:C{i} :C{})", (i + 1) % 96),
            };
            edits.push_str(&edit);
            edits.push('\n');
        }
        let base = axioms(&body);
        let mut pool = axioms(&edits);
        let mut k = Classifier::of(&base);
        let run = limits(if seed % 2 == 0 { 4 } else { 1 });
        k.classify(&run).unwrap();
        for round in 0..2 {
            for i in (1..pool.len()).rev() {
                pool.swap(i, rng.below(i + 1));
            }
            k.add(&pool);
            let mut held = base.clone();
            held.extend_from_slice(&pool);
            for count in [0, 1, 31, 64] {
                if count != 0 {
                    let removed = held.split_off(held.len() - count);
                    k.remove(&removed);
                }
                let got = k.classify(&run).unwrap();
                let fresh = Classifier::of(&held).classify(&limits(1)).unwrap();
                let case = (seed, round, count);
                assert!(got.stats.incremental, "{case:?}: {:?}", got.stats);
                assert_eq!(
                    got.taxonomy.unsatisfiable().collect::<Vec<_>>(),
                    fresh.taxonomy.unsatisfiable().collect::<Vec<_>>(),
                    "{case:?}",
                );
                assert_eq!(got.taxonomy, fresh.taxonomy, "{case:?}");
            }
        }
    }
}
