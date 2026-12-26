//! Structural oracle for the normalized axioms that kept OWL 2 EL runs patch (roadmap
//! item 1254). After each edit, the patched state must give the same normalized axioms,
//! the same met classes and individuals, and an index whose tables and rules agree in
//! both directions with a normalization of every held axiom over the same interner.

use super::*;

fn kinds(body: &str) -> Vec<AxiomKind> {
    crate::ofn_read::parse(&format!(
        "Prefix(:=<urn:norm:>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nPrefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)\nPrefix(xsd:=<http://www.w3.org/2001/XMLSchema#>)\nOntology(\n{body}\n)"
    ))
    .expect("test ontology")
    .axioms
    .into_iter()
    .map(|a| a.kind)
    .collect()
}

fn lim(threads: usize) -> Limits {
    Limits {
        threads,
        ..Limits::default()
    }
}

fn patches() -> usize {
    retained_norm::PATCHES.with(|c| c.get())
}

/// Runs `sat` over `now` with the edit from `before`, which holds the last run's axioms.
fn edit(sat: &mut Saturation, before: &[AxiomKind], now: &[AxiomKind], threads: usize) {
    edit_with_answer_shard(sat, before, now, threads, 0, 1);
}

fn edit_with_answer_shard(
    sat: &mut Saturation,
    before: &[AxiomKind],
    now: &[AxiomKind],
    threads: usize,
    shard: usize,
    shards: usize,
) {
    let then: FxHashSet<&AxiomKind> = before.iter().collect();
    let next: FxHashSet<&AxiomKind> = now.iter().collect();
    assert_eq!(next.len(), now.len(), "a held axiom is held once");
    let added: Vec<&AxiomKind> = now.iter().filter(|k| !then.contains(k)).collect();
    let removed: Vec<&AxiomKind> = before.iter().filter(|k| !next.contains(k)).collect();
    let refs: Vec<&AxiomKind> = now.iter().collect();
    let out = sat
        .classify(
            &refs,
            Some(Changes {
                added: &added,
                removed: &removed,
            }),
            &lim(threads),
        )
        .expect("kept run");
    let mut other = Saturation::new();
    let fresh = other
        .classify(&refs, None, &lim(threads))
        .expect("fresh run");
    assert_eq!(out.taxonomy, fresh.taxonomy, "taxonomy parity");
    assert_eq!(out.consistent, fresh.consistent);
    // the instances of each class of the signature, which a stale context of an
    // individual would change (roadmap item 1365)
    let kept = answers_in_shard(sat, &other, shard, shards);
    assert_eq!(
        kept,
        answers_in_shard(&other, &other, shard, shards),
        "instances"
    );
    // the comparison reads instances: a consistent run that meets a named individual
    // lists it among the instances of owl:Thing
    let named = other
        .interner
        .met_individuals
        .iter()
        .enumerate()
        .any(|(i, &m)| m && !index::is_anonymous(&other.interner.individuals[i]));
    if fresh.consistent && named {
        assert!(
            sat.describe(&Class::thing())
                .is_some_and(|d| !d.instances.is_empty()),
            "owl:Thing has instances"
        );
    }
}

/// A class with its satisfiability and instances, when the run describes it.
type Answer = (Class, Option<(bool, Vec<NamedIndividual>)>);

/// The satisfiability and the instances of each class in the signature of `of`, and of
/// `owl:Thing`, as `sat` describes them, restricted to one shard.
fn answers_in_shard(sat: &Saturation, of: &Saturation, shard: usize, shards: usize) -> Vec<Answer> {
    let mut classes: Vec<Class> = (0..of.interner.classes.len())
        .filter(|&id| of.interner.met.get(id).copied().unwrap_or(false))
        .map(|id| of.interner.classes[id].clone())
        .collect();
    classes.push(Class::thing());
    classes.sort();
    classes
        .into_iter()
        .skip(shard)
        .step_by(shards)
        .map(|c| {
            let d = sat
                .describe(&c)
                .map(|d| (d.satisfiable, sorted(&d.instances)));
            (c, d)
        })
        .collect()
}

fn sorted<T: Ord + Clone>(v: &[T]) -> Vec<T> {
    let mut v = v.to_vec();
    v.sort();
    v
}

fn met_ids(m: &[bool]) -> Vec<usize> {
    m.iter()
        .enumerate()
        .filter(|(_, b)| **b)
        .map(|(i, _)| i)
        .collect()
}

/// Compares the kept state of `sat` with a normalization of every axiom of `now` over
/// the same interner.
fn oracle(sat: &mut Saturation, now: &[AxiomKind]) {
    let all: Vec<&AxiomKind> = now.iter().collect();
    // the list that a kept run reads, without the class assertions that another one
    // stands for (roadmap item 1281)
    let (list, _) = interchangeable(&all, 0, &lim(1)).unwrap();
    let filtered = list.is_some();
    let refs = list.unwrap_or(all);
    let source = sat.source_len;
    sat.source_len = filtered.then_some(now.len());
    assert!(
        sat.retained_norm.is_some(),
        "the run keeps its normalized axioms"
    );
    let none = Vec::new();
    let orig = sat.index.take();
    // the patch with an empty edit, as a kept run gives it
    let before = patches();
    let (ax_a, ix_a, _, out_a, vis_a, _) = sat
        .build_with(
            &refs,
            &none,
            None,
            1,
            0,
            0,
            &lim(1),
            AttemptProvenance::Ineligible,
            Some(Delta {
                changes: Changes::default(),
                patch: true,
                premises: false,
                index_diff: false,
                additive_el: false,
            }),
        )
        .expect("patched build");
    assert_eq!(patches(), before + 1, "the oracle's build patched");
    let met_a = met_ids(&sat.interner.met);
    let ind_a = met_ids(&sat.interner.met_individuals);
    let kept = sat.retained_norm.take().expect("patch keeps the state");
    // every axiom normalized again over the same interner
    let (mut ax_b, ix_b, _, out_b, vis_b) = sat
        .build(
            &refs,
            &none,
            None,
            1,
            0,
            0,
            &lim(1),
            AttemptProvenance::Ineligible,
        )
        .expect("full build");
    assert!(
        sat.retained_norm.is_none(),
        "a build without an edit keeps nothing"
    );
    assert_eq!(met_a, met_ids(&sat.interner.met), "met classes");
    assert_eq!(
        ind_a,
        met_ids(&sat.interner.met_individuals),
        "met individuals"
    );
    assert_eq!(sorted(&ax_a.subs), sorted(&ax_b.subs), "inclusions");
    let sets = |ax: &Axioms| sorted(&ax.disjoint);
    assert_eq!(sets(&ax_a), sets(&ax_b), "disjointness sets");
    assert_eq!(sorted(&ax_a.classes), sorted(&ax_b.classes), "classes");
    assert_eq!(sorted(&ax_a.role_subs), sorted(&ax_b.role_subs));
    assert_eq!(sorted(&ax_a.chains), sorted(&ax_b.chains));
    assert_eq!(sorted(&ax_a.reflexive), sorted(&ax_b.reflexive));
    assert_eq!(sorted(&ax_a.ranges), sorted(&ax_b.ranges));
    assert_eq!(sorted(&ax_a.functional), sorted(&ax_b.functional));
    assert_eq!(sorted(&ax_a.individuals), sorted(&ax_b.individuals));
    assert_eq!(ax_a.keys.len(), ax_b.keys.len());
    assert!(ax_a.horn.is_none() && ax_b.horn.is_none());
    assert_eq!(vis_a, vis_b, "visible named classes");
    assert_eq!(out_a, out_b);
    // the index the step patched in place reads what a build over every axiom reads
    // (roadmap item 1365)
    assert!(
        orig.as_ref().is_some_and(|ix| ix.counts.is_some()),
        "a run that keeps its normalized axioms keeps the index's counts"
    );
    if let Some(ix) = orig.as_ref() {
        let nodes = sat.interner.len();
        let built = Index::build_counted(&mut ax_b, &mut sat.interner, None, &|| false, true)
            .expect("counted build");
        assert_eq!(sat.interner.len(), nodes, "the build interns nothing new");
        ix.assert_patch_equivalent(&built);
    }
    // the index of the patch reads the same rules as that of every axiom
    let poll = || Ok::<(), ()>(());
    let same = |a: &Index, b: &Index| a.same_tables_el_with_stop(b, &|| false) == Some(true);
    assert!(same(&ix_a, &ix_b) && same(&ix_b, &ix_a), "tables");
    assert!(
        ix_a.changed(&ix_b, &poll).unwrap().iter().all(|c| !c),
        "patched index against the full one"
    );
    assert!(
        ix_b.changed(&ix_a, &poll).unwrap().iter().all(|c| !c),
        "full index against the patched one"
    );
    // the counts agree with a state built from the full normalization
    let mut ax_c = ax_b;
    ax_c.classes.truncate(ax_c.classes.len() - vis_b);
    let fresh = retained_norm::RetainedNorm::retain(
        &ax_c,
        ax_c.classes.len(),
        &ax_c.disjoint,
        &refs,
        true,
        &sat.interner,
        &lim(1),
    )
    .unwrap()
    .expect("a duplicate-free EL ontology is kept");
    let trim = |m: &[u32]| {
        let mut m = m.to_vec();
        while m.last() == Some(&0) {
            m.pop();
        }
        m
    };
    assert_eq!(trim(kept.mentions()), trim(fresh.mentions()), "mentions");
    let (counts, exact) = kept.individual_counts();
    let (fresh_counts, fresh_exact) = fresh.individual_counts();
    assert_eq!(exact, fresh_exact, "exact individual counts");
    assert_eq!(trim(counts), trim(fresh_counts), "individual counts");
    assert_eq!(kept.filtered, filtered, "the state follows the list");
    sat.retained_norm = Some(kept);
    drop(ix_a);
    sat.index = orig;
    sat.source_len = source;
}

/// Runs the edits `steps` from `base`, checking every step against a fresh run and the
/// oracle, and returns the number of kept runs that patched.
fn sequence(base: &str, steps: &[&str], threads: usize) -> usize {
    let _check = retained_norm::Scoped::set(&index::CHECK_CHANGED, true);
    let mut sat = Saturation::new();
    let mut held = kinds(base);
    let refs: Vec<&AxiomKind> = held.iter().collect();
    sat.classify(&refs, None, &lim(threads)).unwrap();
    assert!(
        sat.retained_norm.is_none(),
        "a run without an edit keeps nothing"
    );
    let start = patches();
    for (i, step) in steps.iter().enumerate() {
        let now = kinds(step);
        edit(&mut sat, &held, &now, threads);
        assert!(
            sat.retained_norm.is_some(),
            "step {i} keeps the normalized axioms"
        );
        let after = patches();
        oracle(&mut sat, &now);
        // the oracle's own patch does not count as the step's
        retained_norm::PATCHES.with(|c| c.set(after));
        held = now;
    }
    patches() - start
}

const BASE: &str = "SubClassOf(:A :B)\n\
    SubClassOf(:B :C)\n\
    SubClassOf(:D ObjectSomeValuesFrom(:r :A))\n\
    SubClassOf(ObjectSomeValuesFrom(:r :C) :E)\n\
    EquivalentClasses(:F ObjectIntersectionOf(:A :E))\n\
    DisjointClasses(:C :G)\n\
    SubObjectPropertyOf(:r :s)";

fn with(lines: &[&str]) -> String {
    let mut s = BASE.to_string();
    for l in lines {
        s.push('\n');
        s.push_str(l);
    }
    s
}

#[test]
fn edits_patch_and_match_a_full_normalization() {
    let steps = [
        with(&["SubClassOf(:H :A)"]),
        with(&["SubClassOf(:H :A)", "SubClassOf(:I :H)"]),
        with(&["SubClassOf(:I :H)"]),
        BASE.to_string(),
        with(&["SubClassOf(:H :A)"]),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    // the first edit normalizes every axiom and keeps them, the others patch
    assert_eq!(sequence(BASE, &steps, 1), steps.len() - 1);
}

#[test]
fn a_class_whose_only_axiom_gives_nothing_leaves_the_signature() {
    let steps = [
        with(&["SubClassOf(:X :A)"]),
        with(&[
            "SubClassOf(:X :A)",
            "EquivalentClasses(:Q :Q)",
            "SubClassOf(:T owl:Thing)",
        ]),
        with(&["SubClassOf(:X :A)", "SubClassOf(:T owl:Thing)"]),
        with(&["SubClassOf(:X :A)"]),
        with(&["SubClassOf(:X :A)", "EquivalentClasses(:Q :Q)"]),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    assert_eq!(sequence(BASE, &steps, 1), steps.len() - 1);
}

#[test]
fn an_inclusion_that_two_axioms_give_stays_until_both_go() {
    let steps = [
        with(&["SubClassOf(:P :A)"]),
        with(&["SubClassOf(:P :A)", "EquivalentClasses(:P :A)"]),
        with(&["EquivalentClasses(:P :A)"]),
        BASE.to_string(),
        with(&["SubClassOf(:P :A)", "EquivalentClasses(:A :P)"]),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    assert_eq!(sequence(BASE, &steps, 1), steps.len() - 1);
}

#[test]
fn disjointness_and_declaration_edits_patch() {
    let steps = [
        with(&["Declaration(Class(:Z))"]),
        with(&["Declaration(Class(:Z))", "DisjointClasses(:A :D)"]),
        with(&["DisjointClasses(:A :D)", "DisjointClasses(:E :F :G)"]),
        with(&["DisjointClasses(:E :F :G)"]),
        with(&["Declaration(Class(:Z))", "SubClassOf(:Z owl:Nothing)"]),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    assert_eq!(sequence(BASE, &steps, 1), steps.len() - 1);
}

#[test]
fn a_parallel_normalization_keeps_what_a_serial_one_does() {
    // More axioms than two of the test's chunks, on two threads. The last axioms name
    // classes that the first chunk interns, in a disjointness set and an intersection.
    let n = MIN_AXIOMS + 64;
    let mut base = String::new();
    for i in 0..n {
        base.push_str(&format!(
            "SubClassOf(:C{i} :C{})\nSubClassOf(:D{i} ObjectSomeValuesFrom(:r :C{i}))\n",
            i / 2
        ));
    }
    base.push_str(&format!(
        "DisjointClasses(:C1 :D{} :C{})\nEquivalentClasses(:Q ObjectIntersectionOf(:C2 :D{}))\n",
        n - 1,
        n - 2,
        n - 3
    ));
    let held = kinds(&base);
    assert!(held.len() > 2 * MIN_AXIOMS);
    let steps = [
        format!("{base}SubClassOf(:X :C3)"),
        format!("{base}SubClassOf(:X :C3)\nSubClassOf(:Y :X)"),
        format!("{base}SubClassOf(:Y :X)\nDisjointClasses(:X :D5)"),
        base.clone(),
    ];
    // the run that keeps the state normalizes every axiom in more than one chunk
    let mut sat = Saturation::new();
    let refs: Vec<&AxiomKind> = held.iter().collect();
    sat.classify(&refs, None, &lim(2)).unwrap();
    let first = kinds(&steps[0]);
    let _chunks = retained_norm::Scoped::set(&retained_norm::CHUNKS, 0);
    let then: FxHashSet<&AxiomKind> = held.iter().collect();
    let added: Vec<&AxiomKind> = first.iter().filter(|k| !then.contains(k)).collect();
    let refs: Vec<&AxiomKind> = first.iter().collect();
    sat.classify(
        &refs,
        Some(Changes {
            added: &added,
            removed: &[],
        }),
        &lim(2),
    )
    .unwrap();
    assert!(
        retained_norm::CHUNKS.with(|c| c.get()) >= 2,
        "the kept state comes from a normalization in chunks"
    );
    assert!(sat.retained_norm.is_some());
    oracle(&mut sat, &first);
    let mut held = first;
    let start = patches();
    for step in &steps[1..] {
        let now = kinds(step);
        edit(&mut sat, &held, &now, 2);
        let after = patches();
        oracle(&mut sat, &now);
        retained_norm::PATCHES.with(|c| c.set(after));
        held = now;
    }
    assert_eq!(patches() - start, steps.len() - 1);
}

#[test]
fn edits_the_patch_does_not_cover_normalize_every_axiom() {
    let mut sat = Saturation::new();
    let mut held = kinds(BASE);
    let refs: Vec<&AxiomKind> = held.iter().collect();
    sat.classify(&refs, None, &lim(1)).unwrap();
    let step = |sat: &mut Saturation, held: &mut Vec<AxiomKind>, body: String| {
        let now = kinds(&body);
        let before = patches();
        edit(sat, held, &now, 1);
        *held = now;
        patches() - before
    };
    assert_eq!(step(&mut sat, &mut held, with(&["SubClassOf(:H :A)"])), 0);
    assert!(sat.retained_norm.is_some());
    // an assertion about a named individual patches (roadmap item 1365), and one about
    // an anonymous individual does not
    assert_eq!(
        step(
            &mut sat,
            &mut held,
            with(&["SubClassOf(:H :A)", "ClassAssertion(:A :a)"])
        ),
        1
    );
    assert!(sat.retained_norm.is_some());
    oracle(&mut sat, &held.clone());
    assert_eq!(
        step(
            &mut sat,
            &mut held,
            with(&[
                "SubClassOf(:H :A)",
                "ClassAssertion(:A :a)",
                "ClassAssertion(:A _:x)"
            ])
        ),
        0
    );
    assert!(sat.retained_norm.is_some());
    oracle(&mut sat, &held.clone());
    assert_eq!(
        step(
            &mut sat,
            &mut held,
            with(&["SubClassOf(:H :A)", "ClassAssertion(:A :a)"])
        ),
        0
    );
    assert!(sat.retained_norm.is_some());
    // an additive EL+ role axiom patches the retained normalization, while removing it
    // starts the run again
    assert_eq!(
        step(
            &mut sat,
            &mut held,
            with(&[
                "SubClassOf(:H :A)",
                "ClassAssertion(:A :a)",
                "SubObjectPropertyOf(:s :t)"
            ])
        ),
        1
    );
    assert_eq!(
        step(
            &mut sat,
            &mut held,
            with(&["SubClassOf(:H :A)", "ClassAssertion(:A :a)"])
        ),
        0
    );
    // a class axiom with a data property
    assert_eq!(
        step(
            &mut sat,
            &mut held,
            with(&[
                "SubClassOf(:H :A)",
                "SubClassOf(:H DataSomeValuesFrom(:d rdfs:Literal))"
            ])
        ),
        0
    );
    // an axiom outside OWL 2 EL keeps nothing
    step(
        &mut sat,
        &mut held,
        with(&["SubClassOf(:H :A)", "SubClassOf(:H ObjectUnionOf(:A :B))"]),
    );
    assert!(
        sat.retained_norm.is_none(),
        "a run outside OWL 2 EL keeps nothing"
    );
    // Back inside, the run that changes the tier starts again without the edit, and so
    // keeps nothing. The next edit keeps the normalized axioms, and the one after it
    // patches them.
    assert_eq!(step(&mut sat, &mut held, with(&["SubClassOf(:H :A)"])), 0);
    assert_eq!(step(&mut sat, &mut held, BASE.to_string()), 0);
    assert!(sat.retained_norm.is_some());
    assert_eq!(step(&mut sat, &mut held, with(&["SubClassOf(:H :A)"])), 1);
    oracle(&mut sat, &held.clone());
}

#[test]
fn an_axiom_held_twice_is_not_kept() {
    let mut sat = Saturation::new();
    let base = kinds(BASE);
    let mut twice: Vec<&AxiomKind> = base.iter().collect();
    twice.push(&base[0]);
    sat.classify(&twice, None, &lim(1)).unwrap();
    let extra = kinds("SubClassOf(:H :A)");
    twice.push(&extra[0]);
    sat.classify(
        &twice,
        Some(Changes {
            added: &[&extra[0]],
            removed: &[],
        }),
        &lim(1),
    )
    .unwrap();
    assert!(
        sat.retained_norm.is_none(),
        "the counts would take a repeated axiom for two"
    );
}

#[test]
fn a_budget_that_refuses_the_state_keeps_none() {
    let run = |extra: usize| {
        let _extra = retained_norm::Scoped::set(&retained_norm::EXTRA_ESTIMATE, extra);
        let limits = Limits {
            threads: 1,
            max_memory: Some(1 << 30),
            ..Limits::default()
        };
        let mut sat = Saturation::new();
        let base = kinds(BASE);
        let refs: Vec<&AxiomKind> = base.iter().collect();
        sat.classify(&refs, None, &limits).unwrap();
        let now = kinds(&with(&["SubClassOf(:H :A)"]));
        let added: Vec<&AxiomKind> = now[now.len() - 1..].iter().collect();
        let refs: Vec<&AxiomKind> = now.iter().collect();
        let out = sat.classify(
            &refs,
            Some(Changes {
                added: &added,
                removed: &[],
            }),
            &limits,
        );
        (
            out.expect("the run itself fits"),
            sat.retained_norm.is_some(),
        )
    };
    let (kept, retained) = run(0);
    assert!(retained, "the budget admits the state");
    let (refused, none) = run(2 << 30);
    assert!(!none, "the budget refuses the state");
    assert_eq!(kept.taxonomy, refused.taxonomy);
}

#[test]
fn kept_memory_counts_the_state() {
    let mut sat = Saturation::new();
    let base = kinds(BASE);
    let refs: Vec<&AxiomKind> = base.iter().collect();
    sat.classify(&refs, None, &lim(1)).unwrap();
    let now = kinds(&with(&["SubClassOf(:H :A)"]));
    let added: Vec<&AxiomKind> = now[now.len() - 1..].iter().collect();
    let refs: Vec<&AxiomKind> = now.iter().collect();
    let out = sat
        .classify(
            &refs,
            Some(Changes {
                added: &added,
                removed: &[],
            }),
            &lim(1),
        )
        .unwrap();
    let held = sat.retained_norm.as_ref().expect("kept state").bytes();
    assert!(held > 0);
    let ix = sat.index.take().unwrap();
    let with_state = sat.index_bytes(&ix);
    let r = sat.retained_norm.take();
    let without = sat.index_bytes(&ix);
    sat.retained_norm = r;
    sat.index = Some(ix);
    assert_eq!(with_state, without + held);
    assert!(out.stats.memory >= without + held);
}

/// A kept edit under a cap at the peak it reaches without the kept state, set as a
/// memory budget and as a pool's grant, answers with the fresh taxonomy. The state counts
/// as the kept contexts do, so the kept run passes the cap and starts again in full, as
/// a kept run does when its contexts do not fit (roadmap item 1263), while the same edit
/// without the state stays incremental under that cap.
#[test]
fn a_cap_at_the_peak_without_the_state_answers_as_a_fresh_run() {
    cap_at_the_peak_without_the_state(false);
}

/// With partial answers allowed, the memory stop of a patched run under such a cap
/// still starts again as a fresh run, which answers in full, instead of answering in
/// part.
#[test]
fn a_partial_memory_stop_of_a_patched_run_retries_fresh() {
    cap_at_the_peak_without_the_state(true);
}

fn cap_at_the_peak_without_the_state(partial: bool) {
    fn refs(v: &[AxiomKind]) -> Vec<&AxiomKind> {
        v.iter().collect()
    }
    let mut body = String::from(BASE);
    for i in 0..300 {
        body.push_str(&format!(
            "\nSubClassOf(:K{i} :K{})\nSubClassOf(:K{i} ObjectSomeValuesFrom(:r :K{}))",
            i / 2,
            i / 3
        ));
    }
    // Keep the name inventory fixed. Otherwise a fresh table reserves
    // spare slots for two more names than the edited table, obscuring
    // the cost of retaining the normalization state.
    body.push_str("\nSubClassOf(:W :K1)\nSubClassOf(:V :K2)");
    let base = kinds(&body);
    let warm = kinds(&format!("{body}\nSubClassOf(:W :A)"));
    let now = kinds(&format!("{body}\nSubClassOf(:W :A)\nSubClassOf(:V :K7)"));
    // the kept state from a warm-up edit, then the edit under the limits
    let run = |off: bool, limits: &Limits| {
        let _off = retained_norm::Scoped::set(&retained_norm::OFF, off);
        let mut sat = Saturation::new();
        sat.classify(&refs(&base), None, &lim(1)).unwrap();
        let w = refs(&warm);
        sat.classify(
            &w,
            Some(Changes {
                added: &[w[w.len() - 1]],
                removed: &[],
            }),
            &lim(1),
        )
        .unwrap();
        let kept = sat.retained_norm.is_some();
        let n = refs(&now);
        let out = sat.classify(
            &n,
            Some(Changes {
                added: &[n[n.len() - 1]],
                removed: &[],
            }),
            limits,
        );
        (out, kept)
    };
    let (off, kept_off) = run(true, &lim(1));
    let off = off.unwrap();
    assert!(!kept_off && off.stats.incremental);
    let (on, kept_on) = run(false, &lim(1));
    let on = on.unwrap();
    assert!(kept_on && on.stats.incremental);
    assert!(on.stats.peak_memory > off.stats.peak_memory);
    let fresh = Saturation::new()
        .classify(&refs(&now), None, &lim(1))
        .unwrap();
    assert_eq!(on.taxonomy, fresh.taxonomy);
    let cap = off.stats.peak_memory;
    let capped = Limits {
        max_memory: Some(cap),
        partial,
        ..lim(1)
    };
    let pooled = || {
        let paid = std::sync::Arc::new(AtomicUsize::new(0));
        Limits {
            charge: Some(std::sync::Arc::new(move |n: usize| {
                let was = paid.load(Ordering::SeqCst);
                was + n <= cap && {
                    paid.fetch_add(n, Ordering::SeqCst);
                    true
                }
            })),
            partial,
            ..lim(1)
        }
    };
    // without the state the edit fits the cap and stays incremental
    let (out, _) = run(true, &capped);
    assert!(out.unwrap().stats.incremental);
    for (name, limits) in [("cap", capped.clone()), ("pool", pooled())] {
        let (out, _) = run(false, &limits);
        let out = out.unwrap_or_else(|e| panic!("{name}: {e:?}"));
        assert!(out.complete, "{name}: the answer is complete");
        assert_eq!(out.taxonomy, fresh.taxonomy, "{name}");
        assert_eq!(out.consistent, fresh.consistent, "{name}");
        assert!(!out.stats.incremental, "{name}: the kept run starts again");
    }
}

#[test]
fn an_edit_at_the_bound_patches_and_a_larger_one_normalizes_every_axiom() {
    let floor = patch_bound(0);
    let lines = |p: &str, n: usize| -> Vec<String> {
        (0..n).map(|i| format!("SubClassOf(:{p}{i} :A)")).collect()
    };
    let at: Vec<String> = lines("X", floor);
    let over: Vec<String> = lines("Y", floor + 1);
    let mut held = vec!["SubClassOf(:H :A)"];
    let warm = with(&held);
    held.extend(at.iter().map(String::as_str));
    let at_bound = with(&held);
    let mut held = vec!["SubClassOf(:H :A)"];
    held.extend(over.iter().map(String::as_str));
    let over_bound = with(&held);
    // the first step keeps the state, the second adds `floor` axioms and the third
    // removes them, and the last adds one axiom more than the bound
    let steps = [warm.clone(), at_bound, warm, over_bound];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    assert_eq!(sequence(BASE, &steps, 1), 2);
}

#[test]
fn a_bound_grows_with_the_ontology() {
    assert_eq!(patch_bound(0), PATCH_FLOOR);
    assert_eq!(patch_bound(8 * PATCH_FLOOR), PATCH_FLOOR);
    assert_eq!(patch_bound(8 * PATCH_FLOOR + 8), PATCH_FLOOR + 1);
}

#[test]
fn class_edits_patch_beside_nominals_keys_and_equal_individuals() {
    let base = "SubClassOf(:A :B)\n\
        ClassAssertion(:A :a)\n\
        SubClassOf(:N ObjectOneOf(:a))\n\
        SameIndividual(:a :b)\n\
        HasKey(:A (:p) ())\n\
        ObjectPropertyAssertion(:p :a :c)\n\
        SubClassOf(:B ObjectSomeValuesFrom(:p ObjectOneOf(:c)))";
    let add = |lines: &[&str]| -> String {
        let mut s = base.to_string();
        for l in lines {
            s.push('\n');
            s.push_str(l);
        }
        s
    };
    let steps = [
        add(&["SubClassOf(:H :A)"]),
        add(&["SubClassOf(:H :A)", "SubClassOf(:I :N)"]),
        add(&["SubClassOf(:I :N)", "DisjointClasses(:H :N)"]),
        add(&[
            "SubClassOf(:I :N)",
            "EquivalentClasses(:J ObjectSomeValuesFrom(:p :N))",
        ]),
        base.to_string(),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    assert_eq!(sequence(base, &steps, 1), steps.len() - 1);
}

#[test]
fn class_edits_patch_beside_a_data_key_and_different_individuals() {
    // with the values 1 and 1.0 the key makes :a and :b equal against
    // `DifferentIndividuals`, and with 1 and 2 it does not
    for second in ["\"1.0\"^^xsd:decimal", "\"2\"^^xsd:integer"] {
        let base = format!(
            "HasKey(:K () (:d))\n\
             ClassAssertion(:K :a)\n\
             ClassAssertion(:K :b)\n\
             DataPropertyAssertion(:d :a \"1\"^^xsd:integer)\n\
             DataPropertyAssertion(:d :b {second})\n\
             DifferentIndividuals(:a :b)\n\
             SubClassOf(:K :L)"
        );
        let add = |lines: &[&str]| -> String {
            let mut s = base.clone();
            for l in lines {
                s.push('\n');
                s.push_str(l);
            }
            s
        };
        let steps = [
            add(&["SubClassOf(:H :K)"]),
            add(&["SubClassOf(:H :K)", "SubClassOf(:L :M)"]),
            add(&["SubClassOf(:L :M)", "DisjointClasses(:H :M)"]),
            base.clone(),
        ];
        let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
        assert_eq!(sequence(&base, &steps, 1), steps.len() - 1, "{second}");
    }
}

#[test]
fn scoped_flags_restore_on_panic() {
    let r = std::panic::catch_unwind(|| {
        let _off = retained_norm::Scoped::set(&retained_norm::OFF, true);
        let _extra = retained_norm::Scoped::set(&retained_norm::EXTRA_ESTIMATE, 7);
        panic!("a failing assertion");
    });
    assert!(r.is_err());
    assert!(!retained_norm::OFF.with(|c| c.get()));
    assert_eq!(retained_norm::EXTRA_ESTIMATE.with(|c| c.get()), 0);
}

/// A raw caller whose list comes to hold an axiom twice after the state is kept,
/// first reported as an addition and then left out of the edit, and which then removes
/// the axiom, answers as a fresh run. The counts would hold the repeated axiom twice
/// and keep its inclusion after the removal.
#[test]
fn a_repeat_after_warm_up_normalizes_every_axiom() {
    let base = kinds(BASE);
    let extra = kinds("SubClassOf(:X :A)\nSubClassOf(:Y :B)\nSubClassOf(:W :C)");
    let (x, y, w) = (&extra[0], &extra[1], &extra[2]);
    fn join<'a>(base: &'a [AxiomKind], tail: &[&'a AxiomKind]) -> Vec<&'a AxiomKind> {
        base.iter().chain(tail.iter().copied()).collect()
    }
    fn check(
        sat: &mut Saturation,
        now: &[&AxiomKind],
        added: &[&AxiomKind],
        removed: &[&AxiomKind],
    ) {
        let out = sat
            .classify(now, Some(Changes { added, removed }), &lim(1))
            .expect("kept run");
        let fresh = Saturation::new().classify(now, None, &lim(1)).unwrap();
        assert_eq!(out.taxonomy, fresh.taxonomy, "taxonomy parity");
    }
    let mut sat = Saturation::new();
    sat.classify(&join(&base, &[x, y]), None, &lim(1)).unwrap();
    check(&mut sat, &join(&base, &[x, y, w]), &[w], &[]);
    assert!(
        sat.retained_norm.is_some(),
        "the warm-up edit keeps the state"
    );
    let before = patches();
    check(&mut sat, &join(&base, &[x, x, y, w]), &[x], &[]);
    assert_eq!(patches(), before, "a list with a repeat does not patch");
    assert!(sat.retained_norm.is_none(), "nor keeps the state");
    check(&mut sat, &join(&base, &[x, y, y, w]), &[], &[]);
    check(&mut sat, &join(&base, &[y, y, w]), &[], &[x]);
    assert_eq!(patches(), before);
}

/// Under `el_only`, two definitions of one datatype resolve to the later one, so a list
/// that swaps them changes what the data restrictions stand for without an edit that
/// names a datatype. Such a run neither patches nor keeps the state.
#[test]
fn reordered_datatype_definitions_do_not_patch() {
    let el = Limits {
        el_only: true,
        ..lim(1)
    };
    let defs = kinds(
        "DatatypeDefinition(:D xsd:string)\nDatatypeDefinition(:D xsd:decimal)\n\
         SubClassOf(:A DataSomeValuesFrom(:d :D))\n\
         SubClassOf(DataSomeValuesFrom(:d xsd:decimal) :B)\n\
         SubClassOf(:W :E)\nSubClassOf(:A :C)",
    );
    let (string, decimal, w, ac) = (&defs[0], &defs[1], &defs[4], &defs[5]);
    let rest = [&defs[2], &defs[3]];
    let mut sat = Saturation::new();
    let first: Vec<&AxiomKind> = [string, decimal].into_iter().chain(rest).collect();
    sat.classify(&first, None, &el).unwrap();
    let warm: Vec<&AxiomKind> = first.iter().copied().chain([w]).collect();
    sat.classify(
        &warm,
        Some(Changes {
            added: &[w],
            removed: &[],
        }),
        &el,
    )
    .unwrap();
    assert!(
        sat.retained_norm.is_none(),
        "a superseded definition keeps no state"
    );
    let before = patches();
    let swapped: Vec<&AxiomKind> = [decimal, string]
        .into_iter()
        .chain(rest)
        .chain([w, ac])
        .collect();
    let out = sat
        .classify(
            &swapped,
            Some(Changes {
                added: &[ac],
                removed: &[],
            }),
            &el,
        )
        .unwrap();
    assert_eq!(patches(), before, "the swapped list does not patch");
    let fresh = Saturation::new().classify(&swapped, None, &el).unwrap();
    assert_eq!(out.taxonomy, fresh.taxonomy, "taxonomy parity");
}

/// Removals that leave tombstones in the table of inclusions keep its bytes at the
/// table's size, which removals do not shrink.
#[test]
fn removals_keep_the_bytes_of_the_inclusion_table() {
    let n = 400;
    let mut body = String::from(BASE);
    for i in 0..n {
        body.push_str(&format!("\nSubClassOf(:T{i} :T{})", i + 1));
    }
    let mut sat = Saturation::new();
    let mut held = kinds(&body);
    let refs: Vec<&AxiomKind> = held.iter().collect();
    sat.classify(&refs, None, &lim(1)).unwrap();
    let warm = kinds(&format!("{body}\nSubClassOf(:H :A)"));
    edit(&mut sat, &held, &warm, 1);
    held = warm;
    let (len, bytes) = sat.retained_norm.as_ref().unwrap().subs_table();
    assert!(len > n);
    // remove the chain 60 axioms at a time, and add a few back, without a resize
    let mut low = 0;
    while low + 60 < n {
        low += 60;
        let mut now = String::from(BASE);
        for i in low..n {
            now.push_str(&format!("\nSubClassOf(:T{i} :T{})", i + 1));
        }
        now.push_str("\nSubClassOf(:H :A)");
        let now = kinds(&now);
        edit(&mut sat, &held, &now, 1);
        held = now;
        let (left, b) = sat.retained_norm.as_ref().unwrap().subs_table();
        assert!(left < len);
        assert_eq!(b, bytes, "{left} entries keep the table's bytes");
    }
}

/// One wide equivalence that adds many inclusions grows the table of inclusions, and
/// the patch admits that growth before it allocates.
#[test]
fn a_wide_edit_admits_the_growth_of_the_state() {
    let mut sat = Saturation::new();
    let held = kinds(&with(&["SubClassOf(:H :A)"]));
    let base = kinds(BASE);
    let refs: Vec<&AxiomKind> = base.iter().collect();
    sat.classify(&refs, None, &lim(1)).unwrap();
    edit(&mut sat, &base, &held, 1);
    assert!(sat.retained_norm.is_some());
    let wide: Vec<String> = (0..200).map(|i| format!(":E{i}")).collect();
    let now = kinds(&with(&[
        "SubClassOf(:H :A)",
        &format!("EquivalentClasses({})", wide.join(" ")),
    ]));
    let before = patches();
    let _growth = retained_norm::Scoped::set(&retained_norm::GROWTH, (0, 0));
    edit(&mut sat, &held, &now, 1);
    assert_eq!(patches(), before + 1, "the wide edit patches");
    let (bound, grown) = retained_norm::GROWTH.with(|g| g.get());
    assert!(grown > 0, "the state grows");
    assert!(
        bound >= grown,
        "the admitted bound {bound} covers the growth {grown}"
    );
    oracle(&mut sat, &now);
}

#[test]
fn a_wide_axiom_polls_inside_the_walk() {
    let wide: Vec<String> = (0..5000).map(|i| format!(":E{i}")).collect();
    let k = kinds(&format!("EquivalentClasses({})", wide.join(" ")));
    let mut it = Interner::default();
    for c in &wide {
        let iri = format!("urn:norm:{}", &c[1..]);
        it.class(&crate::model::Class::new(iri));
    }
    let stop = Limits {
        cancelled: Some(std::sync::Arc::new(|| true)),
        ..lim(1)
    };
    let mut n = 0usize;
    let _visits = retained_norm::Scoped::set(&retained_norm::VISITS, 0);
    let r = retained_norm::each_class(&k[0], &it, &stop, &mut |_| n += 1);
    assert!(matches!(r, Err(Error::Cancelled)));
    assert!(n < 5000, "the walk stops inside the axiom");
    let visits = retained_norm::VISITS.with(|v| v.get());
    assert!(
        visits <= retained_norm::POLL_STEP,
        "the walk visits {visits} of 5000 classes, and none after the poll that stops it"
    );
    // without a stop, the walk names every class once for each occurrence
    let mut ids = Vec::new();
    assert!(retained_norm::each_class(&k[0], &it, &lim(1), &mut |id| ids.push(id)).unwrap());
    assert_eq!(ids.len(), 5000);
}

#[test]
fn removing_the_last_occurrences_keeps_the_order() {
    let mut v: Vec<u32> = (0..10_000).map(|i| i % 7).collect();
    let mut want = v.clone();
    // the last 3 and the last 5 go
    let last = |w: &Vec<u32>, x: u32| w.iter().rposition(|&e| e == x).unwrap();
    let i = last(&want, 3);
    want.remove(i);
    let i = last(&want, 5);
    want.remove(i);
    assert!(retained_norm::remove_last(&mut v, &[3, 5], &lim(1)).unwrap());
    assert_eq!(v, want);
    assert!(!retained_norm::remove_last(&mut v, &[99], &lim(1)).unwrap());
}

/// About 3,300 distinct inclusions over 100 classes, near the capacity of their table, and
/// the edit that adds enough new inclusions between those classes to grow the table.
fn dense() -> (String, impl Fn(usize) -> String) {
    let mut body = String::from(BASE);
    for i in 0..100 {
        for j in (i + 1)..(i + 43).min(100) {
            body.push_str(&format!("\nSubClassOf(:T{i} :T{j})"));
        }
    }
    let pairs: Vec<(usize, usize)> = (0..100)
        .flat_map(|i| ((i + 1)..(i + 43).min(100)).map(move |j| (j, i)))
        .collect();
    let more = move |k: usize| {
        pairs[..k]
            .iter()
            .map(|(a, b)| format!("\nSubClassOf(:T{a} :T{b})"))
            .collect::<String>()
    };
    (body, more)
}

/// The patch counts on the build's budget, before it allocates, what it holds beside the
/// kept state: the normalized edit, the growth of the table of inclusions and the
/// flattened axioms. The heap the patch allocates, on top of the kept state and the
/// interner it starts from, stays under the budget's peak.
#[test]
fn a_patch_counts_what_it_allocates() {
    let (body, more) = dense();
    let base = kinds(&body);
    let warm = kinds(&format!("{body}\nSubClassOf(:H :A)"));
    let mut sat = Saturation::new();
    let refs: Vec<&AxiomKind> = base.iter().collect();
    sat.classify(&refs, None, &lim(1)).unwrap();
    edit(&mut sat, &base, &warm, 1);
    let (len, bytes) = sat.retained_norm.as_ref().unwrap().subs_table();
    // a table of b buckets of 12-byte entries takes 13 b + 16 bytes and holds 7 b / 8
    let buckets = (bytes - 16) / 13;
    let k = buckets * 7 / 8 - len + 8;
    assert!(k <= patch_bound(warm.len()), "{k} added axioms patch");
    let now = kinds(&format!("{body}\nSubClassOf(:H :A){}", more(k)));
    let added: Vec<&AxiomKind> = now[warm.len()..].iter().collect();
    assert_eq!(added.len(), k);
    let refs: Vec<&AxiomKind> = now.iter().collect();
    let r = sat.retained_norm.take().unwrap();
    let limits = lim(1);
    let budget = numeric::Budget::new(&limits, r.bytes(), None);
    budget.baseline(sat.interner.bytes()).unwrap();
    sat.interner.ranges.begin(budget.clone());
    let pre = r.bytes() + sat.interner.bytes();
    let (out, sample) = numeric::tests::measure(|| {
        sat.patch_norm(
            r,
            &refs,
            Changes {
                added: &added,
                removed: &[],
            },
            &limits,
        )
    });
    sat.interner.ranges.end();
    let PatchedNorm {
        state: r,
        ax,
        grown,
        ..
    } = out.unwrap().expect("the edit patches");
    assert!(r.subs_table().1 > bytes, "the table of inclusions grew");
    assert!(sample.peak > 0);
    assert!(
        budget.peak() >= pre + sample.peak,
        "the budget's peak {} covers the {pre} bytes held before and the {} the patch allocated",
        budget.peak(),
        sample.peak
    );
    drop((r, ax, grown));
}

/// A kept run whose tracked EL dependencies are dropped starts again next time, so it
/// keeps no normalized axioms, also when it patched them.
#[test]
fn a_run_that_drops_its_el_dependencies_keeps_no_state() {
    let base = "SubClassOf(:A :B)\n\
        ClassAssertion(:A :a)\n\
        SubClassOf(:N ObjectOneOf(:a))\n\
        SubClassOf(:B ObjectSomeValuesFrom(:p ObjectOneOf(:c)))\n\
        SubClassOf(:W ObjectOneOf(:w))\n\
        SubClassOf(:W :WTag)\n\
        SubClassOf(ObjectIntersectionOf(ObjectOneOf(:w) :WTag) :WHit)\n\
        SubClassOf(:Q1 ObjectSomeValuesFrom(:s :W))\n\
        SubClassOf(:Q2 ObjectSomeValuesFrom(:s :W))";
    let mut sat = Saturation::new();
    let held = kinds(base);
    let refs: Vec<&AxiomKind> = held.iter().collect();
    sat.classify(&refs, None, &lim(1)).unwrap();
    let warm = kinds(&format!("{base}\nSubClassOf(:H :A)"));
    edit(&mut sat, &held, &warm, 1);
    assert!(
        sat.retained_norm.is_some(),
        "the warm-up edit keeps the state"
    );
    let now = kinds(&format!("{base}\nSubClassOf(:H :A)\nSubClassOf(:I :N)"));
    let before = patches();
    el_test_hooks::with_force_no_track(|| edit(&mut sat, &warm, &now, 1));
    assert_eq!(patches(), before + 1, "the edit patched");
    assert!(sat.entangled, "the run dropped its tracked EL dependencies");
    assert!(sat.retained_norm.is_none(), "and keeps no state");
}

/// The fixture of the partial-answer tests: a kept state from a warm-up edit, then a
/// patched edit that gives each of 600 kept contexts 101 more subsumers, so that most of
/// the edit's memory grows inside its saturation.
fn capped_edit(limits: &Limits) -> (Result<Classification, Error>, Vec<AxiomKind>) {
    let mut body = String::from(BASE);
    for i in 1..600 {
        body.push_str(&format!(
            "\nSubClassOf(:K{i} :K{})\nSubClassOf(:K{i} ObjectSomeValuesFrom(:r :K{}))",
            i / 2,
            i / 3
        ));
    }
    for j in 0..100 {
        body.push_str(&format!("\nSubClassOf(:V{j} :V{})", j + 1));
    }
    let base = kinds(&body);
    let warm = kinds(&format!("{body}\nSubClassOf(:W :A)"));
    let now = kinds(&format!("{body}\nSubClassOf(:W :A)\nSubClassOf(:K0 :V0)"));
    let mut sat = Saturation::new();
    let refs: Vec<&AxiomKind> = base.iter().collect();
    sat.classify(&refs, None, &lim(1)).unwrap();
    let w: Vec<&AxiomKind> = warm.iter().collect();
    sat.classify(
        &w,
        Some(Changes {
            added: &[w[w.len() - 1]],
            removed: &[],
        }),
        &lim(1),
    )
    .unwrap();
    assert!(sat.retained_norm.is_some());
    let n: Vec<&AxiomKind> = now.iter().collect();
    let out = sat.classify(
        &n,
        Some(Changes {
            added: &[n[n.len() - 1]],
            removed: &[],
        }),
        limits,
    );
    if out.as_ref().is_ok_and(|o| !o.complete) {
        assert!(
            sat.retained_norm.is_none(),
            "a partial answer keeps no state"
        );
    }
    (out, now)
}

/// Caps below the peak of a patched edit, with partial answers allowed, never give a
/// partial answer where a fresh run under the same cap answers in full, and at least one
/// of them stops a patched run inside its saturation, which then starts again.
#[test]
fn a_partial_memory_stop_inside_saturation_retries_fresh() {
    let _retries = retained_norm::Scoped::set(&retained_norm::PARTIAL_RETRIES, 0);
    let (top, now) = capped_edit(&lim(1));
    let top = top.unwrap();
    assert!(top.stats.incremental);
    let refs: Vec<&AxiomKind> = now.iter().collect();
    let peak = top.stats.peak_memory;
    for i in 1..=120 {
        let limits = Limits {
            max_memory: Some(peak - peak * i / 240),
            partial: true,
            ..lim(1)
        };
        let (kept, _) = capped_edit(&limits);
        let fresh = Saturation::new().classify(&refs, None, &limits);
        if let (Ok(kept), Ok(fresh)) = (&kept, &fresh)
            && fresh.complete
        {
            assert!(
                kept.complete,
                "cap {:?}: the patched run answers in full",
                limits.max_memory
            );
            assert_eq!(kept.taxonomy, fresh.taxonomy);
        }
    }
    assert!(
        retained_norm::PARTIAL_RETRIES.with(|c| c.get()) > 0,
        "a cap stopped a patched run inside its saturation"
    );
}

/// A cancellation that lands inside a patched run's saturation, with partial answers
/// allowed, gives a partial answer that keeps no state.
#[test]
fn a_partial_answer_after_a_cancellation_keeps_no_state() {
    let count = |k: usize| {
        let polls = std::sync::Arc::new(AtomicUsize::new(0));
        let p = polls.clone();
        let limits = Limits {
            partial: true,
            cancelled: Some(std::sync::Arc::new(move || {
                p.fetch_add(1, Ordering::Relaxed) + 1 >= k
            })),
            ..lim(1)
        };
        let (out, _) = capped_edit(&limits);
        (out, polls.load(Ordering::Relaxed))
    };
    let (full, polls) = count(usize::MAX);
    assert!(full.unwrap().complete);
    let mut incomplete = 0;
    for k in (1..polls).step_by((polls / 200).max(1)) {
        if let (Ok(out), _) = count(k)
            && !out.complete
        {
            incomplete += 1;
        }
    }
    assert!(
        incomplete > 0,
        "a cancellation of {polls} polls gave a partial answer"
    );
}

/// The first edit of a run with tracked EL dependencies normalizes every axiom, and the
/// assembly of the dependencies counts the normalized axioms the run keeps beside them.
#[test]
fn the_dependency_assembly_counts_the_kept_axioms() {
    let _assembly = retained_norm::Scoped::set(&retained_norm::ASSEMBLY, (0, 0));
    let base = "SubClassOf(:A :B)\n\
        ClassAssertion(:A :a)\n\
        SubClassOf(:W ObjectOneOf(:w))\n\
        SubClassOf(:W :WTag)\n\
        SubClassOf(ObjectIntersectionOf(ObjectOneOf(:w) :WTag) :WHit)\n\
        SubClassOf(:Q1 ObjectSomeValuesFrom(:s :W))";
    let mut sat = Saturation::new();
    let held = kinds(base);
    let refs: Vec<&AxiomKind> = held.iter().collect();
    sat.classify(&refs, None, &lim(1)).unwrap();
    let warm = kinds(&format!(
        "{base}\nSubClassOf(:Q2 ObjectSomeValuesFrom(:s :W))"
    ));
    let w: Vec<&AxiomKind> = warm.iter().collect();
    let out = sat
        .classify(
            &w,
            Some(Changes {
                added: &[w[w.len() - 1]],
                removed: &[],
            }),
            &lim(1),
        )
        .unwrap();
    assert!(out.stats.incremental);
    let (peak, src) = retained_norm::ASSEMBLY.with(|c| c.get());
    assert!(peak > 0, "the run assembled its tracked EL dependencies");
    assert!(src > 0, "beside the normalized axioms it keeps");
    assert!(sat.retained_norm.is_some());
}

/// A saturation over `held` with a kept state, from a warm-up edit that adds `SubClassOf(:H
/// :A)` to it, whose distinct axioms skip the check for repeats.
fn kept(held: &str) -> (Saturation, Vec<AxiomKind>) {
    kept_with_answer_shard(held, 0, 1)
}

fn kept_with_answer_shard(held: &str, shard: usize, shards: usize) -> (Saturation, Vec<AxiomKind>) {
    let base = kinds(held);
    let warm = kinds(&format!("{held}\nSubClassOf(:H :A)"));
    let mut sat = Saturation::new();
    let refs: Vec<&AxiomKind> = base.iter().collect();
    sat.classify(&refs, None, &lim(1)).unwrap();
    edit_with_answer_shard(&mut sat, &base, &warm, 1, shard, shards);
    assert!(
        sat.retained_norm.is_some(),
        "the warm-up edit keeps the state"
    );
    (sat, warm)
}

/// One wide axiom over classes the interner holds is refused by a memory cap and by a
/// refusing pool before its normalization allocates the operands or the inclusions.
#[test]
fn a_wide_edit_is_refused_before_it_allocates() {
    const N: usize = 2_000;
    let names: Vec<String> = (0..N).map(|i| format!(":W{i}")).collect();
    let mut held = String::from(BASE);
    for n in &names {
        held.push_str(&format!("\nDeclaration(Class({n}))"));
    }
    for wide in ["EquivalentClasses", "DisjointClasses"] {
        for pool in [false, true] {
            let (mut sat, warm) = kept(&held);
            sat.distinct_axioms = true;
            let edit = kinds(&format!("{wide}({})", names.join(" ")));
            let added: Vec<&AxiomKind> = edit.iter().collect();
            let mut now: Vec<&AxiomKind> = warm.iter().collect();
            now.extend(added.iter().copied());
            let r = sat.retained_norm.take().unwrap();
            let pre = r.bytes() + sat.interner.bytes();
            let room = pre + 4096;
            let limits = if pool {
                let granted = std::sync::Arc::new(AtomicUsize::new(0));
                Limits {
                    charge: Some(std::sync::Arc::new(move |more| {
                        granted.fetch_add(more, Ordering::Relaxed) + more <= room
                    })),
                    ..lim(1)
                }
            } else {
                Limits {
                    max_memory: Some(room),
                    ..lim(1)
                }
            };
            let budget = numeric::Budget::new(&limits, r.bytes(), None);
            budget.baseline(sat.interner.bytes()).unwrap();
            sat.interner.ranges.begin(budget.clone());
            let (out, sample) = numeric::tests::measure(|| {
                sat.patch_norm(
                    r,
                    &now,
                    Changes {
                        added: &added,
                        removed: &[],
                    },
                    &limits,
                )
            });
            sat.interner.ranges.end();
            assert!(
                matches!(out, Err(Error::Memory { .. })),
                "{wide}, pool {pool}: the wide edit is refused"
            );
            assert!(
                sample.peak < N * std::mem::size_of::<Ex>(),
                "{wide}, pool {pool}: {} bytes were allocated before the refusal",
                sample.peak
            );
        }
    }
}

/// The bound that the normalization of an edit admits before each axiom covers what the
/// axiom's normalization allocates, for wide axioms over classes the interner holds,
/// into empty lists and into full ones.
#[test]
fn the_bound_of_a_wide_axiom_covers_its_normalization() {
    let names: Vec<String> = (0..3000).map(|i| format!(":W{i}")).collect();
    let mut it = Interner::default();
    it.ensure_top_bottom();
    for c in &names {
        it.class(&crate::model::Class::new(format!("urn:norm:{}", &c[1..])));
    }
    let limits = lim(1);
    let budget = numeric::Budget::new(&limits, 0, None);
    it.ranges.begin(budget.clone());
    for wide in ["EquivalentClasses", "DisjointClasses"] {
        for full in [false, true] {
            let k = kinds(&format!("{wide}({})", names.join(" ")));
            let mut out = Normalized::default();
            if full {
                out.ax.subs = Vec::with_capacity(4);
                out.ax.subs.extend([(0, 0); 4]);
                out.ax.disjoint = Vec::with_capacity(1);
                out.ax.disjoint.push(vec![0, 1]);
            }
            let _bound = retained_norm::Scoped::set(&retained_norm::DELTA_BOUND, 0);
            let (r, sample) =
                numeric::tests::measure(|| normalize_delta(&[&k[0]], &mut it, &mut out, &limits));
            r.unwrap();
            let bound = retained_norm::DELTA_BOUND.with(|c| c.get());
            assert!(sample.peak > 0);
            assert!(
                sample.peak <= bound,
                "{wide}, full {full}: the bound {bound} covers the {} bytes allocated",
                sample.peak
            );
            assert!(
                bound <= 4 * sample.peak,
                "{wide}, full {full}: the bound {bound} stays near the {} bytes allocated",
                sample.peak
            );
        }
    }
    it.ranges.end();
}

/// The bound of a patch covers the first entries of empty lists of disjointness sets and
/// declared classes, and of lists with one entry, which a vector grows to its minimum
/// capacity.
#[test]
fn the_apply_bound_covers_the_minimum_capacity() {
    let empty = "SubClassOf(:A :B)\nSubClassOf(:B :C)\nSubClassOf(:G :C)";
    let one =
        "SubClassOf(:A :B)\nSubClassOf(:B :C)\nDisjointClasses(:C :G)\nDeclaration(Class(:G))";
    for held in [empty, one] {
        let (mut sat, _) = kept(held);
        let mut r = sat.retained_norm.take().unwrap();
        let add = kinds("DisjointClasses(:H :A)\nDeclaration(Class(:H))");
        let added: Vec<&AxiomKind> = add.iter().collect();
        let gone = Normalized::default();
        let mut new = Normalized::default();
        normalize_axioms(
            &added,
            0,
            &vec![false; added.len()],
            &mut sat.interner,
            &mut new,
            &lim(1),
            None,
        )
        .unwrap();
        assert_eq!(new.ax.disjoint.len(), 1);
        assert_eq!(new.ax.classes.len(), 1);
        let bound = r.apply_bound(
            &gone.ax,
            &new.ax,
            sat.interner.classes.len(),
            sat.interner.individuals.len(),
        );
        let (ok, sample) = numeric::tests::measure(|| {
            r.apply(&gone.ax, &[], &new.ax, &added, &sat.interner, &lim(1))
        });
        assert!(ok.unwrap().is_some(), "the edit applies");
        assert!(
            sample.peak <= bound,
            "the bound {bound} covers the {} bytes that the patch allocated",
            sample.peak
        );
    }
}

/// Copying wide disjointness sets out of the kept state polls by the classes it copies,
/// and not only every so many sets.
#[test]
fn copying_wide_sets_polls_inside_them() {
    let mut held = String::from(BASE);
    for s in 0..2 {
        let names: Vec<String> = (0..4100).map(|i| format!(":S{s}x{i}")).collect();
        held.push_str(&format!("\nDisjointClasses({})", names.join(" ")));
    }
    let ks = kinds(&held);
    let refs: Vec<&AxiomKind> = ks.iter().collect();
    let mut interner = Interner::new();
    let mut norm = Normalized::default();
    let limits = lim(1);
    normalize_axioms(
        &refs,
        0,
        &vec![false; refs.len()],
        &mut interner,
        &mut norm,
        &limits,
        None,
    )
    .unwrap();
    let declared = norm.ax.classes.len();
    let r = retained_norm::RetainedNorm::retain(
        &norm.ax,
        declared,
        &norm.ax.disjoint,
        &refs,
        true,
        &interner,
        &limits,
    )
    .unwrap()
    .expect("wide disjoint ontology is kept");
    let _polls = retained_norm::Scoped::set(&retained_norm::COPY_POLLS, 0);
    let ax = r.flatten(&mut interner, &limits).unwrap();
    assert!(ax.disjoint.len() >= 3);
    let polls = retained_norm::COPY_POLLS.with(|c| c.get());
    assert!(polls >= 2, "{polls} polls over two sets of 4,100 classes");
}

/// A patched run whose first taxonomy is refused sheds its tracked EL dependencies and
/// the normalized axioms it kept, answers as a fresh run does, and reports a size
/// without either.
#[test]
fn a_taxonomy_retry_sheds_the_kept_state() {
    let base = "SubClassOf(:A :B)\n\
        ClassAssertion(:A :a)\n\
        SubClassOf(:N ObjectOneOf(:a))\n\
        SubClassOf(:B ObjectSomeValuesFrom(:p ObjectOneOf(:c)))\n\
        SubClassOf(:W ObjectOneOf(:w))\n\
        SubClassOf(:W :WTag)\n\
        SubClassOf(ObjectIntersectionOf(ObjectOneOf(:w) :WTag) :WHit)\n\
        SubClassOf(:Q1 ObjectSomeValuesFrom(:s :W))\n\
        SubClassOf(:Q2 ObjectSomeValuesFrom(:s :W))";
    let now = kinds(&format!("{base}\nSubClassOf(:H :A)\nSubClassOf(:I :N)"));
    let refs: Vec<&AxiomKind> = now.iter().collect();
    let last = [refs[refs.len() - 1]];
    let run = |halt: bool| {
        let (mut sat, _) = kept(base);
        let before = patches();
        let _halt = retained_norm::Scoped::set(&retained_norm::TAXONOMY_HALT, halt);
        let (out, counts) = el_test_hooks::with_counts(|| {
            sat.classify(
                &refs,
                Some(Changes {
                    added: &last,
                    removed: &[],
                }),
                &lim(1),
            )
        });
        assert_eq!(patches(), before + 1, "the edit patched");
        (sat, out.unwrap(), counts)
    };
    let (twin, plain, _) = run(false);
    assert!(
        !twin.el_deps.is_empty(),
        "the run keeps its EL dependencies"
    );
    let state = twin.retained_norm.as_ref().map(|r| r.bytes()).unwrap();
    let deps = twin.el_deps.bytes();
    let (sat, out, counts) = run(true);
    assert!(counts.taxonomy_shed >= 1, "the taxonomy retry shed");
    assert!(sat.entangled && sat.el_deps.is_empty());
    assert!(
        sat.retained_norm.is_none(),
        "and keeps no normalized axioms"
    );
    let fresh = Saturation::new().classify(&refs, None, &lim(1)).unwrap();
    assert_eq!(out.taxonomy, fresh.taxonomy);
    assert_eq!(out.taxonomy, plain.taxonomy);
    assert!(
        out.stats.memory + state <= plain.stats.memory.saturating_sub(deps) + 64,
        "the {} bytes reported leave out the {state} bytes of the state and the {deps} of the dependencies, from {}",
        out.stats.memory,
        plain.stats.memory
    );
}

/// A wide edit under a cap of three times what its patch allocates still patches, so the
/// admitted bounds stay near what the patch holds.
#[test]
fn a_wide_edit_under_a_cap_near_its_need_patches() {
    const N: usize = 2_000;
    let names: Vec<String> = (0..N).map(|i| format!(":W{i}")).collect();
    let mut held = String::from(BASE);
    for n in &names {
        held.push_str(&format!("\nDeclaration(Class({n}))"));
    }
    for wide in ["EquivalentClasses", "DisjointClasses"] {
        let run = |cap: Option<usize>| {
            let (mut sat, warm) = kept(&held);
            sat.distinct_axioms = true;
            let edit = kinds(&format!("{wide}({})", names.join(" ")));
            let added: Vec<&AxiomKind> = edit.iter().collect();
            let mut now: Vec<&AxiomKind> = warm.iter().collect();
            now.extend(added.iter().copied());
            let r = sat.retained_norm.take().unwrap();
            let pre = r.bytes() + sat.interner.bytes();
            let limits = Limits {
                max_memory: cap.map(|c| pre + c),
                ..lim(1)
            };
            let budget = numeric::Budget::new(&limits, r.bytes(), None);
            budget.baseline(sat.interner.bytes()).unwrap();
            sat.interner.ranges.begin(budget.clone());
            let (out, sample) = numeric::tests::measure(|| {
                sat.patch_norm(
                    r,
                    &now,
                    Changes {
                        added: &added,
                        removed: &[],
                    },
                    &limits,
                )
            });
            sat.interner.ranges.end();
            (out.map(|o| o.is_some()), sample.peak)
        };
        let (open, need) = run(None);
        assert!(open.unwrap(), "{wide}: the edit patches");
        let (capped, _) = run(Some(3 * need));
        assert!(
            matches!(capped, Ok(true)),
            "{wide}: a cap of 3 x {need} bytes above the held state patches"
        );
    }
}

/// A kept OWL 2 EL edit normalizes the premises of its changed axioms under the build's
/// budget, so that one wide axiom over classes the interner holds is refused by a memory
/// cap and by a refusing pool before the operands and the inclusions are allocated. The
/// disjointness repeats two names, so that its signature stays small while its
/// normalization adds an inclusion for each repeat.
#[test]
fn a_wide_premise_edit_is_refused_before_it_allocates() {
    const N: usize = 10_000;
    let held = format!("{BASE}\nDeclaration(Class(:P0))\nDeclaration(Class(:P1))");
    let ops = [":P0", ":P1"].repeat(N / 2).join(" ");
    let edit = kinds(&format!("DisjointClasses({ops})"));
    let run = |limits: &Limits| {
        let (mut sat, warm) = kept(&held);
        // Remove one held axiom alongside the wide addition so the edit runs the
        // non-additive premise-invalidation path rather than additive EL+ diffing.
        let removed = &warm[warm.len() - 1];
        let mut now: Vec<&AxiomKind> = warm[..warm.len() - 1].iter().collect();
        now.push(&edit[0]);
        let _armed = retained_norm::Scoped::set(&retained_norm::PREMISE, Some(Default::default()));
        let (out, _) = numeric::tests::measure(|| {
            sat.classify(
                &now,
                Some(Changes {
                    added: &[&edit[0]],
                    removed: &[removed],
                }),
                limits,
            )
        });
        let probe = retained_norm::PREMISE.with(|c| c.get()).unwrap();
        (out.map(|_| ()), probe)
    };
    let (open, need) = run(&lim(1));
    open.unwrap();
    assert!(need.ran && need.done && !need.refused, "{need:?}");
    assert!(
        need.peak >= N * std::mem::size_of::<Ex>(),
        "the premises of the wide edit allocate {} bytes",
        need.peak
    );
    const ROOM: usize = 4096;
    for pool in [false, true] {
        let limits = if pool {
            Limits {
                charge: Some(std::sync::Arc::new(|more| {
                    more <= ROOM
                        || !retained_norm::PREMISE
                            .with(|c| c.get())
                            .is_some_and(|p| p.ran && !p.done)
                })),
                ..lim(1)
            }
        } else {
            Limits {
                max_memory: Some(need.entry + ROOM),
                ..lim(1)
            }
        };
        let (_, p) = run(&limits);
        assert!(
            p.ran,
            "pool {pool}: the premises normalize after the baseline"
        );
        assert!(p.refused, "pool {pool}: the wide premise is refused, {p:?}");
        assert!(
            p.peak < N * std::mem::size_of::<Ex>(),
            "pool {pool}: {} bytes were allocated before the refusal",
            p.peak
        );
    }
}

/// A kept OWL 2 EL edit of annotations alone has no premises to normalize, so that it
/// admits no bound for them. An annotation with a long property IRI is then refused
/// neither by a cap just above the build's budget at the premises, below the smallest
/// bound of an admitted axiom, nor by a pool that refuses every charge while the premises
/// normalize.
#[test]
fn an_annotation_edit_reserves_no_premises() {
    let long = "L".repeat(100_000);
    let edit = kinds(&format!(
        "AnnotationAssertion(<urn:norm:{long}> :A <urn:norm:x>)"
    ));
    let run = |limits: &Limits| {
        let (mut sat, warm) = kept(BASE);
        let mut now: Vec<&AxiomKind> = warm.iter().collect();
        now.push(&edit[0]);
        let _armed = retained_norm::Scoped::set(&retained_norm::PREMISE, Some(Default::default()));
        let _bound = retained_norm::Scoped::set(&retained_norm::DELTA_BOUND, 0);
        let out = sat.classify(
            &now,
            Some(Changes {
                added: &[&edit[0]],
                removed: &[],
            }),
            limits,
        );
        let probe = retained_norm::PREMISE.with(|c| c.get()).unwrap();
        let bound = retained_norm::DELTA_BOUND.with(|c| c.get());
        assert_eq!(bound, 0, "no annotation is admitted, {probe:?}");
        (out.map(|_| ()), probe)
    };
    let (open, need) = run(&lim(1));
    open.unwrap();
    assert!(need.ran && need.done && !need.refused, "{need:?}");
    // below the smallest bound of an admitted axiom, its entry for a partial use
    const ROOM: usize = 256;
    for pool in [false, true] {
        let limits = if pool {
            Limits {
                charge: Some(std::sync::Arc::new(|_| {
                    !retained_norm::PREMISE
                        .with(|c| c.get())
                        .is_some_and(|p| p.ran && !p.done)
                })),
                ..lim(1)
            }
        } else {
            Limits {
                max_memory: Some(need.entry + ROOM),
                ..lim(1)
            }
        };
        let (out, p) = run(&limits);
        assert!(p.ran && p.done, "pool {pool}: the premises run, {p:?}");
        assert!(
            !p.refused,
            "pool {pool}: the annotation reserves nothing, {p:?}"
        );
        if pool {
            out.expect("pool true: the edit classifies");
        }
    }
}

/// The bound of a disjointness that repeats one wide intersection the interner holds
/// counts one operand vector of the intersection beside the top-level one, and one
/// inclusion for each repeat, so that it stays near what the normalization allocates
/// and a cap near that need patches.
#[test]
fn a_nested_wide_edit_patches_near_its_need() {
    const N: usize = 300;
    let names: Vec<String> = (0..N).map(|i| format!(":W{i}")).collect();
    let wide = format!("ObjectIntersectionOf({})", names.join(" "));
    let held = format!("{BASE}\nSubClassOf(:Q {wide})");
    let edit = kinds(&format!("DisjointClasses({})", vec![wide; N].join(" ")));
    // the bound beside what the normalization allocates
    {
        let (mut sat, _) = kept(&held);
        let limits = lim(1);
        let budget = numeric::Budget::new(&limits, 0, None);
        sat.interner.ranges.begin(budget.clone());
        let mut out = Normalized::default();
        let _bound = retained_norm::Scoped::set(&retained_norm::DELTA_BOUND, 0);
        let (r, sample) = numeric::tests::measure(|| {
            normalize_delta(&[&edit[0]], &mut sat.interner, &mut out, &limits)
        });
        sat.interner.ranges.end();
        r.unwrap();
        assert!(out.partial.is_empty());
        assert_eq!(
            out.ax.subs.len(),
            N - 1,
            "an inclusion in owl:Nothing per repeat"
        );
        let bound = retained_norm::DELTA_BOUND.with(|c| c.get());
        assert!(
            sample.peak <= bound,
            "the bound {bound} covers the {} bytes allocated",
            sample.peak
        );
        assert!(
            bound <= 4 * sample.peak,
            "the bound {bound} stays near the {} bytes allocated",
            sample.peak
        );
    }
    let run = |cap: Option<usize>| {
        let (mut sat, warm) = kept(&held);
        sat.distinct_axioms = true;
        let added: Vec<&AxiomKind> = edit.iter().collect();
        let mut now: Vec<&AxiomKind> = warm.iter().collect();
        now.extend(added.iter().copied());
        let r = sat.retained_norm.take().unwrap();
        let pre = r.bytes() + sat.interner.bytes();
        let limits = Limits {
            max_memory: cap.map(|c| pre + c),
            ..lim(1)
        };
        let budget = numeric::Budget::new(&limits, r.bytes(), None);
        budget.baseline(sat.interner.bytes()).unwrap();
        sat.interner.ranges.begin(budget.clone());
        let (out, sample) = numeric::tests::measure(|| {
            sat.patch_norm(
                r,
                &now,
                Changes {
                    added: &added,
                    removed: &[],
                },
                &limits,
            )
        });
        sat.interner.ranges.end();
        (out.map(|o| o.is_some()), sample.peak)
    };
    let (open, need) = run(None);
    assert!(open.unwrap(), "the edit patches");
    let (capped, _) = run(Some(3 * need));
    assert!(
        matches!(capped, Ok(true)),
        "a cap of 3 x {need} bytes above the held state patches"
    );
}

/// An axiom nested past the depth limit fails its normalization, which then interns the
/// axiom's signature, and its bound covers that signature, which borrows the long IRI
/// the interner already holds instead of copying it. An axiom at the limit normalizes
/// and adds no signature to its bound.
#[test]
fn a_deep_axiom_admits_its_signature() {
    use crate::model::{Class, ClassExpression as C, ObjectProperty};
    let long = Class::new(format!("urn:norm:{}", "L".repeat(100_000)));
    let deep = |levels: usize| {
        let mut c = C::Class(long.clone());
        for _ in 0..levels {
            c = C::some(ObjectProperty::new("urn:norm:r"), c);
        }
        AxiomKind::SubClassOf(c, C::Class(Class::new("urn:norm:A")))
    };
    let mut it = Interner::default();
    it.ensure_top_bottom();
    it.class(&long);
    it.class(&Class::new("urn:norm:A"));
    let limits = lim(1);
    let budget = numeric::Budget::new(&limits, 0, None);
    it.ranges.begin(budget.clone());
    let k = deep(index::MAX_DEPTH + 1);
    let mut out = Normalized::default();
    let _bound = retained_norm::Scoped::set(&retained_norm::DELTA_BOUND, 0);
    let (r, sample) =
        numeric::tests::measure(|| normalize_delta(&[&k], &mut it, &mut out, &limits));
    r.unwrap();
    assert_eq!(out.partial.len(), 1, "the axiom nests too deeply");
    let bound = retained_norm::DELTA_BOUND.with(|c| c.get());
    assert!(
        sample.peak < 100_000,
        "the signature copies no IRI, {} bytes",
        sample.peak
    );
    assert!(
        sample.peak <= bound,
        "the bound {bound} covers the {} bytes allocated",
        sample.peak
    );
    assert!(
        bound < 100_000,
        "the bound {bound} holds no copy of the IRI"
    );
    let k = deep(index::MAX_DEPTH);
    let mut out = Normalized::default();
    let _bound = retained_norm::Scoped::set(&retained_norm::DELTA_BOUND, 0);
    normalize_delta(&[&k], &mut it, &mut out, &limits).unwrap();
    it.ranges.end();
    assert!(out.partial.is_empty(), "an axiom at the limit normalizes");
    assert_eq!(out.ax.subs.len(), 1);
    let at_limit = retained_norm::DELTA_BOUND.with(|c| c.get());
    // the two axioms add the same inclusion and walk no lists, so their bounds differ by
    // the over-depth axiom's signature of two classes alone
    let signature = retained_norm::push_peak(0, 0, 2, std::mem::size_of::<&Class>());
    assert_eq!(
        bound - at_limit,
        signature,
        "the bound {at_limit} of an axiom at the limit holds no signature, beside {bound}"
    );
}

/// A disjointness that repeats a long class name the interner holds, beside an
/// expression nested past the depth limit, interns its signature with about one
/// borrowed entry for each distinct class and no copy of the name. A cap of 16 times what
/// it allocates admits it, and its bound stays below one copy of the name.
#[test]
fn a_deep_axiom_with_repeated_names_admits_near_its_need() {
    use crate::model::{Class, ClassExpression as C, ObjectProperty};
    const COPIES: usize = 64;
    const LEN: usize = 16_384;
    let long = Class::new(format!("urn:norm:{}", "L".repeat(LEN)));
    let a = Class::new("urn:norm:A");
    let r = ObjectProperty::new("urn:norm:r");
    let mut deep = C::Class(a.clone());
    for _ in 0..=index::MAX_DEPTH {
        deep = C::some(r.clone(), deep);
    }
    let mut cs = vec![C::Class(long.clone()); COPIES];
    cs.push(deep);
    let k = AxiomKind::DisjointClasses(cs.into());
    let run = |room: Option<usize>| {
        let mut it = Interner::default();
        it.ensure_top_bottom();
        it.class(&long);
        it.class(&a);
        it.object_role(&r);
        let limits = Limits {
            max_memory: room.map(|room| it.bytes() + room),
            ..lim(1)
        };
        let budget = numeric::Budget::new(&limits, 0, None);
        it.ranges.begin(budget.clone());
        let mut out = Normalized::default();
        let _bound = retained_norm::Scoped::set(&retained_norm::DELTA_BOUND, 0);
        let (r, sample) =
            numeric::tests::measure(|| normalize_delta(&[&k], &mut it, &mut out, &limits));
        it.ranges.end();
        let bound = retained_norm::DELTA_BOUND.with(|c| c.get());
        (r.map(|()| out.partial.len()), sample.peak, bound)
    };
    let (open, need, bound) = run(None);
    assert_eq!(open.unwrap(), 1, "the axiom nests too deeply");
    assert!(
        need <= bound,
        "the bound {bound} covers the {need} bytes allocated"
    );
    // the bound charges a reference for each repeat and an entry for the partial use,
    // which the measured need of a few hundred bytes leaves out (roadmap item 1365)
    let room = 16 * need;
    assert!(room < COPIES * LEN, "the copies of the name would not fit");
    let (capped, _, _) = run(Some(room));
    assert_eq!(
        capped.unwrap_or_else(|e| panic!(
            "a cap of 16 x {need} bytes above the interner admits the axiom, bound {bound}: {e:?}"
        )),
        1
    );
    assert!(
        bound < LEN,
        "the bound {bound} holds no copy of the repeated name"
    );
}

/// The full normalization of an axiom outside OWL 2 EL interns the axiom's signature,
/// whose collection of borrowed classes stays near the axiom's few distinct classes
/// however often it repeats them, whether the repeats follow each other or alternate.
#[test]
fn full_normalization_collects_repeated_classes_near_the_distinct_ones() {
    use crate::model::{Class, ClassExpression as C};
    const N: usize = 1 << 18;
    let (a, b, h) = (
        Class::new("urn:norm:A"),
        Class::new("urn:norm:B"),
        Class::new("urn:norm:H"),
    );
    let same = AxiomKind::DisjointUnion(h.clone(), vec![C::Class(a.clone()); N].into());
    let union = C::ObjectUnionOf([C::Class(a.clone()), C::Class(b.clone())].into());
    let alternate = AxiomKind::DisjointUnion(h.clone(), vec![union; N / 2].into());
    for (name, k) in [("same", &same), ("alternating", &alternate)] {
        let mut it = Interner::default();
        it.ensure_top_bottom();
        for c in [&a, &b, &h] {
            it.class(c);
        }
        let limits = lim(1);
        let budget = numeric::Budget::new(&limits, 0, None);
        it.ranges.begin(budget.clone());
        let mut out = Normalized::default();
        let (r, sample) = numeric::tests::measure(|| {
            normalize_axioms(&[k], 0, &[true], &mut it, &mut out, &limits, None)
        });
        it.ranges.end();
        r.unwrap();
        assert!(
            sample.peak < 4096,
            "{name}: the signature of {N} repeats of 3 classes allocates {} bytes",
            sample.peak
        );
    }
}

const WIDE_SET_SHARDS: usize = 8;

/// One disjointness set wider than several poll intervals polls inside its copy, and a
/// cancellation at such a poll stops the copy.
fn check_wide_set_copy(shard: usize) {
    let names: Vec<String> = (0..3 * retained_norm::POLL_STEP + 100)
        .map(|i| format!(":S{i}"))
        .collect();
    let held = format!("{BASE}\nDisjointClasses({})", names.join(" "));
    // Each class description visits the whole signature. Split the warm-up
    // oracle by class while keeping the full-width set in every run.
    let (mut sat, _) = kept_with_answer_shard(&held, shard, WIDE_SET_SHARDS);
    let r = sat.retained_norm.take().unwrap();
    {
        let _polls = retained_norm::Scoped::set(&retained_norm::COPY_POLLS, 0);
        r.flatten(&mut sat.interner, &lim(1)).unwrap();
        let polls = retained_norm::COPY_POLLS.with(|c| c.get());
        assert!(polls >= 3, "{polls} polls over one set of three intervals");
    }
    let _polls = retained_norm::Scoped::set(&retained_norm::COPY_POLLS, 0);
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(|| {
            retained_norm::COPY_POLLS.with(|c| c.get()) >= 2
        })),
        ..lim(1)
    };
    let out = r.flatten(&mut sat.interner, &limits);
    assert!(
        matches!(out, Err(Error::Cancelled)),
        "a cancellation inside the set stops its copy"
    );
}

macro_rules! wide_set_copy_shards {
    ($($part:ident => $shard:literal),+ $(,)?) => {
        $(
            mod $part {
                #[test]
                fn copying_one_wide_set_polls_inside_it() {
                    super::check_wide_set_copy($shard);
                }
            }
        )+
    };
}

wide_set_copy_shards!(
    part_1 => 0,
    part_2 => 1,
    part_3 => 2,
    part_4 => 3,
    part_5 => 4,
    part_6 => 5,
    part_7 => 6,
    part_8 => 7,
);

fn index_patches() -> usize {
    retained_norm::INDEX_PATCHES.with(|c| c.get())
}

/// [`sequence`], also returning the kept runs that patched the index in place
/// (roadmap item 1365). The oracle compares each patched index with a counted build.
fn index_sequence(base: &str, steps: &[&str], threads: usize) -> (usize, usize) {
    let before = index_patches();
    let norm = sequence(base, steps, threads);
    (norm, index_patches() - before)
}

#[test]
fn class_edits_patch_the_index_in_place() {
    let steps = [
        with(&["SubClassOf(:H :A)"]),
        with(&["SubClassOf(:H :A)", "SubClassOf(:I :H)"]),
        with(&["SubClassOf(:I :H)"]),
        BASE.to_string(),
        with(&["SubClassOf(:H :A)"]),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    let (norm, ix) = index_sequence(BASE, &steps, 1);
    assert_eq!(norm, steps.len() - 1);
    assert_eq!(ix, steps.len() - 1, "every patched edit patches the index");
}

#[test]
fn an_inclusion_two_axioms_give_keeps_its_told_subsumer() {
    let two = "SubClassOf(:X ObjectIntersectionOf(:A :B))\nSubClassOf(:X :A)";
    let steps = [
        with(&[two]),
        with(&["SubClassOf(:X ObjectIntersectionOf(:A :B))"]),
        with(&["SubClassOf(:X :A)"]),
        with(&[two]),
        BASE.to_string(),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    assert_eq!(index_sequence(BASE, &steps, 1).1, steps.len() - 1);
}

#[test]
fn an_expression_in_both_polarities_keeps_its_rules() {
    let neg = "SubClassOf(ObjectIntersectionOf(:A :B) :X)";
    let pos = "SubClassOf(:Y ObjectIntersectionOf(:A :B))";
    let some_neg = "SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :B)) :Z)";
    let steps = [
        with(&[neg]),
        with(&[neg, pos]),
        with(&[pos]),
        with(&[pos, some_neg]),
        with(&[some_neg]),
        with(&[neg, pos, some_neg]),
        BASE.to_string(),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    assert_eq!(index_sequence(BASE, &steps, 1).1, steps.len() - 1);
}

#[test]
fn ranged_and_empty_roles_give_successors_and_bottom() {
    let base = format!(
        "{BASE}\nObjectPropertyRange(:r :R)\nSubObjectPropertyOf(:e owl:bottomObjectProperty)\nSubClassOf(:K ObjectSomeValuesFrom(:e :A))"
    );
    let lines = [
        "SubClassOf(:X ObjectSomeValuesFrom(:r :Y))",
        "SubClassOf(:W ObjectSomeValuesFrom(:e :Y))",
        "SubClassOf(ObjectSomeValuesFrom(:e :Y) :V)",
    ];
    let mk = |ls: &[&str]| {
        let mut s = base.clone();
        for l in ls {
            s.push('\n');
            s.push_str(l);
        }
        s
    };
    let steps = [
        mk(&[lines[0]]),
        mk(&[lines[0], lines[1]]),
        mk(&[lines[1], lines[2]]),
        mk(&[lines[2]]),
        mk(&[]),
        mk(&lines),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    assert_eq!(index_sequence(&base, &steps, 1).1, steps.len() - 1);
}

#[test]
fn removing_a_middle_disjointness_set_numbers_the_rest_again() {
    let base = format!("{BASE}\nDisjointClasses(:A :H)\nDisjointClasses(:E :I)");
    let steps = [
        format!("{BASE}\nDisjointClasses(:A :H)\nDisjointClasses(:E :I)\nSubClassOf(:J :A)"),
        format!("{BASE}\nDisjointClasses(:E :I)\nSubClassOf(:J :A)"),
        format!("{BASE}\nDisjointClasses(:E :I)\nDisjointClasses(:A :H :J)"),
        format!("{BASE}\nDisjointClasses(:A :H :J)"),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    assert_eq!(index_sequence(&base, &steps, 1).1, steps.len() - 1);
}

#[test]
fn an_edit_with_a_new_role_builds_the_index() {
    let steps = [
        with(&["SubClassOf(:H :A)"]),
        with(&["SubClassOf(:H ObjectSomeValuesFrom(:t :A))"]),
        with(&[
            "SubClassOf(:H ObjectSomeValuesFrom(:t :A))",
            "SubClassOf(:I :H)",
        ]),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    let (norm, ix) = index_sequence(BASE, &steps, 1);
    assert_eq!(norm, 2);
    // the edit that names a new role builds the index, and the next one patches it
    assert_eq!(ix, 1);
}

#[test]
fn repeated_patches_compact_their_lists() {
    // each step moves the told subsumers of :A, which spill to the end of the array
    // until a later patch lays the array out again
    let mut sat = Saturation::new();
    let mut held = kinds(BASE);
    let refs: Vec<&AxiomKind> = held.iter().collect();
    sat.classify(&refs, None, &lim(1)).unwrap();
    let (mut spilled, mut compacted, mut last) = (false, false, 0);
    let start = index_patches();
    for i in 0..24 {
        let mut s = BASE.to_string();
        for j in 0..=(i % 6) {
            s.push_str(&format!(
                "\nSubClassOf(:A :S{j})\nSubClassOf(:T{i}x{j} ObjectSomeValuesFrom(:r :A))"
            ));
        }
        let now = kinds(&s);
        edit(&mut sat, &held, &now, 1);
        let (g, len) = sat.index.as_ref().expect("index").told_garbage();
        spilled |= g > 0;
        compacted |= spilled && len < last;
        last = len;
        let after = patches();
        oracle(&mut sat, &now);
        retained_norm::PATCHES.with(|c| c.set(after));
        held = now;
    }
    assert_eq!(index_patches() - start, 23);
    assert!(
        spilled && compacted,
        "the told array spilled and was compacted"
    );
}

/// A seeded generator of small OWL 2 EL class axioms over a few names.
struct Gen(u64);

impl Gen {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    fn ce(&mut self, depth: u32) -> String {
        match if depth == 0 { 0 } else { self.next(4) } {
            0 | 1 => format!(":C{}", self.next(8)),
            2 => {
                let (a, b) = (self.ce(depth - 1), self.ce(depth - 1));
                if a == b {
                    a
                } else {
                    format!("ObjectIntersectionOf({a} {b})")
                }
            }
            _ => format!(
                "ObjectSomeValuesFrom(:p{} {})",
                self.next(2),
                self.ce(depth - 1)
            ),
        }
    }
    fn axiom(&mut self) -> String {
        match self.next(8) {
            0 => format!("EquivalentClasses(:C{} {})", self.next(8), self.ce(2)),
            1 => {
                let (a, b) = (self.next(8), self.next(8));
                format!("DisjointClasses(:C{a} :C{})", if a == b { 8 } else { b })
            }
            _ => format!("SubClassOf({} {})", self.ce(2), self.ce(2)),
        }
    }
}

#[test]
fn randomized_class_edits_match_a_built_index() {
    for seed in 0..12u64 {
        let mut g = Gen(seed.wrapping_add(0x9e37));
        let head =
            "ObjectPropertyRange(:p1 :C7)\nSubObjectPropertyOf(:p0 :p1)\nDeclaration(Class(:C0))";
        let mut held: Vec<String> = (0..10).map(|_| g.axiom()).collect();
        let body = |held: &[String]| {
            let mut v: Vec<&String> = held.iter().collect();
            v.sort();
            v.dedup();
            format!(
                "{head}\n{}",
                v.into_iter()
                    .map(String::as_str)
                    .collect::<Vec<_>>()
                    .join("\n")
            )
        };
        let base = body(&held);
        let mut steps = Vec::new();
        for _ in 0..8 {
            for _ in 0..=g.next(3) {
                if !held.is_empty() && g.next(2) == 0 {
                    let i = g.next(held.len() as u64) as usize;
                    held.remove(i);
                } else {
                    held.push(g.axiom());
                }
            }
            steps.push(body(&held));
        }
        steps.dedup();
        let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
        // the edits name no new role and no individual, so every patched state patches
        // the index too
        for threads in [1, 2] {
            let (norm, ix) = index_sequence(&base, &steps, threads);
            assert!(norm > 0, "seed {seed}: the edits patch");
            assert_eq!(
                ix, norm,
                "seed {seed}: every patched state patches the index"
            );
        }
    }
}

/// The kept run of `now` after the run of `before`, with `limits`.
fn edit_with(
    sat: &mut Saturation,
    before: &[AxiomKind],
    now: &[AxiomKind],
    limits: &Limits,
) -> Result<Classification, Error> {
    let then: FxHashSet<&AxiomKind> = before.iter().collect();
    let next: FxHashSet<&AxiomKind> = now.iter().collect();
    let added: Vec<&AxiomKind> = now.iter().filter(|k| !then.contains(k)).collect();
    let removed: Vec<&AxiomKind> = before.iter().filter(|k| !next.contains(k)).collect();
    let refs: Vec<&AxiomKind> = now.iter().collect();
    sat.classify(
        &refs,
        Some(Changes {
            added: &added,
            removed: &removed,
        }),
        limits,
    )
}

/// An edit of class axioms whose index patch does work over several poll intervals.
fn wide_patch_edit() -> String {
    let lines: Vec<String> = (0..24)
        .map(|i| {
            format!(
                "SubClassOf(ObjectIntersectionOf(:N{i} :A) ObjectSomeValuesFrom(:r ObjectIntersectionOf(:M{i} :C)))"
            )
        })
        .collect();
    let refs: Vec<&str> = lines.iter().map(String::as_str).collect();
    let mut s = with(&["SubClassOf(:H :A)"]);
    for l in refs {
        s.push('\n');
        s.push_str(l);
    }
    s
}

/// After a run that patched its index, `steps` are kept runs that each patch the
/// index, checked with the oracle.
fn patched_steps(sat: &mut Saturation, mut held: Vec<AxiomKind>, steps: &[String]) {
    for (i, step) in steps.iter().enumerate() {
        let now = kinds(step);
        let before = index_patches();
        edit(sat, &held, &now, 1);
        assert_eq!(index_patches(), before + 1, "step {i} patches the index");
        let after = patches();
        let ix_after = index_patches();
        oracle(sat, &now);
        retained_norm::PATCHES.with(|c| c.set(after));
        retained_norm::INDEX_PATCHES.with(|c| c.set(ix_after));
        held = now;
    }
}

/// A cancellation at a poll inside the index patch stops the run, which does not count
/// as a patch and keeps nothing it could patch again, and the edits after it match a
/// fresh run and a counted build.
#[test]
fn a_stop_inside_the_index_patch_drops_the_index() {
    let (mut sat, warm) = kept(BASE);
    let now = kinds(&wide_patch_edit());
    let _polls = retained_norm::Scoped::set(&index::PATCH_POLLS, 0);
    let start = index_patches();
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(|| {
            index::PATCH_POLLS.with(|c| c.get()) >= 2
        })),
        ..lim(1)
    };
    let out = edit_with(&mut sat, &warm, &now, &limits);
    assert!(matches!(out, Err(Error::Cancelled)), "{:?}", out.err());
    assert!(
        index::PATCH_POLLS.with(|c| c.get()) >= 2,
        "the stop came at a poll inside the patch"
    );
    assert_eq!(index_patches(), start, "a stopped patch is not a patch");
    assert!(sat.patch_ix.is_none() && sat.index.is_none());
    assert!(sat.patch_changed.is_none() && sat.patch_back.is_none());
    // the run after the stop starts again, and the edits after it patch
    edit(&mut sat, &warm, &now, 1);
    let next = with(&["SubClassOf(:H :A)", "SubClassOf(:I :H)"]);
    if sat.retained_norm.is_some() {
        oracle(&mut sat, &now);
        patched_steps(&mut sat, now, &[next, BASE.to_string()]);
    } else {
        let then = kinds(&next);
        edit(&mut sat, &now, &then, 1);
        patched_steps(&mut sat, then, &[BASE.to_string(), next]);
    }
}

/// A memory budget that refuses what the index patch admits stops the patch before it
/// allocates, and the kept run starts again as a fresh run with the same answer.
#[test]
fn a_refused_index_patch_starts_again() {
    let (mut sat, warm) = kept(BASE);
    let now = kinds(&wide_patch_edit());
    let start = index_patches();
    let _refuse = retained_norm::Scoped::set(&index::PATCH_REFUSE, true);
    edit(&mut sat, &warm, &now, 1);
    assert!(
        !index::PATCH_REFUSE.with(|c| c.get()),
        "the patch reached an admission"
    );
    assert_eq!(index_patches(), start, "the refused patch is not a patch");
    let next = with(&["SubClassOf(:H :A)", "SubClassOf(:I :H)"]);
    let then = kinds(&next);
    edit(&mut sat, &now, &then, 1);
    let _admitted = retained_norm::Scoped::set(&index::PATCH_ADMITTED, 0);
    patched_steps(&mut sat, then, &[wide_patch_edit(), BASE.to_string()]);
    assert!(
        index::PATCH_ADMITTED.with(|c| c.get()) > 0,
        "a patch admits what it allocates"
    );
}

/// Patched sequences over bases whose index has told sources other than inclusions or
/// tables that the patch keeps as they are: a data restriction, self restrictions and a
/// reflexive role with a range.
#[test]
fn bases_with_data_self_and_reflexive_ranged_roles_patch() {
    // each base with the role its edits name, which the base holds
    let extras = [
        (
            "SubClassOf(:K DataSomeValuesFrom(:d xsd:integer))\nSubClassOf(DataSomeValuesFrom(:d xsd:integer) :L)",
            ":r",
        ),
        (
            "SubClassOf(:K ObjectHasSelf(:r))\nSubClassOf(ObjectHasSelf(:s) :L)",
            ":s",
        ),
        (
            "ReflexiveObjectProperty(:q)\nObjectPropertyRange(:q :R)\nSubClassOf(:K ObjectSomeValuesFrom(:q :A))\nSubClassOf(ObjectSomeValuesFrom(:q :R) :L)",
            ":q",
        ),
    ];
    for (extra, role) in extras {
        let some = format!("SubClassOf(:L ObjectSomeValuesFrom({role} :H))");
        let neg = format!("SubClassOf(ObjectSomeValuesFrom({role} :H) :K)");
        let base = format!("{BASE}\n{extra}");
        let mk = |ls: &[&str]| {
            let mut s = base.clone();
            for l in ls {
                s.push('\n');
                s.push_str(l);
            }
            s
        };
        let steps = [
            mk(&["SubClassOf(:H :K)"]),
            mk(&["SubClassOf(:H :K)", &some]),
            mk(&[&some, &neg]),
            mk(&[&neg]),
            mk(&[]),
        ];
        let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
        let (norm, ix) = index_sequence(&base, &steps, 1);
        assert_eq!(norm, steps.len() - 1, "{extra}: the edits patch");
        assert_eq!(ix, norm, "{extra}: every patched state patches the index");
    }
}

/// The axioms of `body` without repeats, which two lines that parse to one axiom give.
fn distinct(body: &str) -> Vec<AxiomKind> {
    let mut seen = FxHashSet::default();
    kinds(body)
        .into_iter()
        .filter(|k| seen.insert(k.clone()))
        .collect()
}

/// Randomized edits over a base large enough to normalize in chunks on more than one
/// thread, each compared with a counted build and a fresh run.
fn check_randomized_parallel_class_edits(seed: u64, threads: usize) {
    let mut g = Gen(seed.wrapping_add(0x51ed));
    // the chunks of a parallel normalization take at least `MIN_AXIOMS` axioms, so
    // simple axioms over other names fill the base past two chunks
    let mut head =
        "ObjectPropertyRange(:p1 :C7)\nSubObjectPropertyOf(:p0 :p1)\nDeclaration(Class(:C0))"
            .to_string();
    for i in 0..2 * MIN_AXIOMS + 64 {
        head.push_str(&format!(
            "\nSubClassOf(:F{i} ObjectSomeValuesFrom(:p{} :C{}))",
            i % 2,
            i % 8
        ));
    }
    let mut held: Vec<String> = (0..40).map(|_| g.axiom()).collect();
    let body = |held: &[String]| {
        let mut v: Vec<&String> = held.iter().collect();
        v.sort();
        v.dedup();
        format!(
            "{head}\n{}",
            v.into_iter()
                .map(String::as_str)
                .collect::<Vec<_>>()
                .join("\n")
        )
    };
    let base = body(&held);
    let mut steps = Vec::new();
    for _ in 0..6 {
        for _ in 0..=g.next(4) {
            if !held.is_empty() && g.next(2) == 0 {
                let i = g.next(held.len() as u64) as usize;
                held.remove(i);
            } else {
                held.push(g.axiom());
            }
        }
        steps.push(body(&held));
    }
    steps.dedup();
    let mut sat = Saturation::new();
    let mut last = distinct(&base);
    let refs: Vec<&AxiomKind> = last.iter().collect();
    sat.classify(&refs, None, &lim(threads)).unwrap();
    let _chunks = retained_norm::Scoped::set(&retained_norm::CHUNKS, 0);
    let first = distinct(&steps[0]);
    edit(&mut sat, &last, &first, threads);
    assert!(
        retained_norm::CHUNKS.with(|c| c.get()) >= 2,
        "seed {seed}: the kept state comes from a normalization in chunks"
    );
    last = first;
    let (start, ix_start) = (patches(), index_patches());
    for step in &steps[1..] {
        let now = distinct(step);
        edit(&mut sat, &last, &now, threads);
        let (after, ix_after) = (patches(), index_patches());
        oracle(&mut sat, &now);
        retained_norm::PATCHES.with(|c| c.set(after));
        retained_norm::INDEX_PATCHES.with(|c| c.set(ix_after));
        last = now;
    }
    let (norm, ix) = (patches() - start, index_patches() - ix_start);
    assert!(norm > 0, "seed {seed}: the edits patch");
    assert_eq!(
        ix, norm,
        "seed {seed}: every patched state patches the index"
    );
}

macro_rules! randomized_parallel_edit_shards {
    ($($part:ident => $seed:literal),+ $(,)?) => {
        $(
            mod $part {
                #[test]
                fn randomized_parallel_class_edits_match_a_built_index_two_threads() {
                    super::check_randomized_parallel_class_edits($seed, 2);
                }

                #[test]
                fn randomized_parallel_class_edits_match_a_built_index_four_threads() {
                    super::check_randomized_parallel_class_edits($seed, 4);
                }
            }
        )+
    };
}

randomized_parallel_edit_shards!(seed_0 => 0, seed_1 => 1, seed_2 => 2, seed_3 => 3);

/// A base of chained inclusions and existential restrictions, large enough that the
/// index patch of [`wide_patch_edit`]'s lines lays out arrays the size of the index.
fn chain_body(n: usize) -> String {
    let mut body = String::from(BASE);
    for i in 0..n {
        body.push_str(&format!(
            "\nSubClassOf(:K{i} :K{})\nSubClassOf(:K{i} ObjectSomeValuesFrom(:r :K{}))\nSubClassOf(ObjectSomeValuesFrom(:r :K{i}) :K{})",
            i / 2,
            i / 3,
            i / 5
        ));
    }
    body
}

/// [`wide_patch_edit`] over `body` in place of [`BASE`].
fn wide_patch_edit_over(body: &str) -> String {
    wide_patch_edit().replacen(BASE, body, 1)
}

/// A memory cap and a refusing pool that the real budget of the build applies refuse
/// an admission inside the index patch for some cap below the kept run's peak, through
/// the scratch guard of the build's budget and not a test hook, and every capped kept
/// run either answers as a fresh run does or stops on memory (roadmap item 1365).
#[test]
fn a_real_cap_refuses_inside_the_index_patch() {
    let body = chain_body(300);
    let now = kinds(&wide_patch_edit_over(&body));
    let refs: Vec<&AxiomKind> = now.iter().collect();
    let fresh = Saturation::new().classify(&refs, None, &lim(1)).unwrap();
    // the kept run's peak and what its patch admits, without a cap
    let (mut sat, warm) = kept(&body);
    let start = index_patches();
    let _admitted = retained_norm::Scoped::set(&index::PATCH_ADMITTED, 0);
    let out = edit_with(&mut sat, &warm, &now, &lim(1)).unwrap();
    assert_eq!(
        index_patches(),
        start + 1,
        "the uncapped edit patches the index"
    );
    assert_eq!(out.taxonomy, fresh.taxonomy);
    let admitted = index::PATCH_ADMITTED.with(|c| c.get());
    assert!(admitted > 0, "the patch admits what it allocates");
    let peak = out.stats.peak_memory;
    let step = (admitted / 16).max(64);
    let pool = |cap: usize| {
        let paid = std::sync::Arc::new(AtomicUsize::new(0));
        Limits {
            charge: Some(std::sync::Arc::new(move |n: usize| {
                let was = paid.load(Ordering::SeqCst);
                was + n <= cap && {
                    paid.fetch_add(n, Ordering::SeqCst);
                    true
                }
            })),
            ..lim(1)
        }
    };
    for (name, make) in [
        (
            "cap",
            &(|cap: usize| Limits {
                max_memory: Some(cap),
                ..lim(1)
            }) as &dyn Fn(usize) -> Limits,
        ),
        ("pool", &pool),
    ] {
        let mut inside = 0;
        for i in 0..48 {
            let cap = peak.saturating_sub(i * step);
            let (mut sat, warm) = kept(&body);
            let _refusals = retained_norm::Scoped::set(&index::PATCH_BUDGET_REFUSALS, 0);
            let out = edit_with(&mut sat, &warm, &now, &make(cap));
            let refused = index::PATCH_BUDGET_REFUSALS.with(|c| c.get());
            match out {
                Ok(out) => {
                    assert!(out.complete, "{name} {cap}: the answer is complete");
                    assert_eq!(out.taxonomy, fresh.taxonomy, "{name} {cap}");
                    assert_eq!(out.consistent, fresh.consistent, "{name} {cap}");
                    if refused > 0 {
                        assert!(
                            !out.stats.incremental,
                            "{name} {cap}: a refused patch starts again"
                        );
                        inside += 1;
                    }
                }
                Err(Error::Memory { .. }) => {}
                Err(e) => panic!("{name} {cap}: {e:?}"),
            }
        }
        assert!(
            inside > 0,
            "{name}: some cap refuses inside the patch and the fresh retry answers"
        );
    }
}

fn patched_invalidations() -> usize {
    retained_norm::PATCHED_INVALIDATIONS.with(|c| c.get())
}

/// A base with class and property assertions, equal and different individuals, a
/// nominal, an object key and a data key, which a kept run tracks by comparing indexes
/// unless it reads the changes from its index patch (roadmap item 1365).
const ABOX: &str = "SubClassOf(:A :B)\n\
    ClassAssertion(:A :a)\n\
    SubClassOf(:N ObjectOneOf(:a))\n\
    SameIndividual(:a :b)\n\
    HasKey(:A (:p) ())\n\
    ObjectPropertyAssertion(:p :a :c)\n\
    SubClassOf(:B ObjectSomeValuesFrom(:p ObjectOneOf(:c)))\n\
    HasKey(:K () (:d))\n\
    ClassAssertion(:K :e)\n\
    ClassAssertion(:K :f)\n\
    DataPropertyAssertion(:d :e \"1\"^^xsd:integer)\n\
    DataPropertyAssertion(:d :f \"2\"^^xsd:integer)\n\
    DifferentIndividuals(:e :f)\n\
    SubClassOf(:K :L)";

fn abox_with(lines: &[&str]) -> String {
    let mut s = ABOX.to_string();
    for l in lines {
        s.push('\n');
        s.push_str(l);
    }
    s
}

/// Edits of class axioms over a base with individuals, keys and data patch the index
/// and invalidate the kept contexts by the expressions the patch gives, which hold
/// every expression a comparison of the two indexes finds, at one and four threads.
#[test]
fn class_edits_beside_individuals_read_the_changes_from_the_patch() {
    let steps = [
        abox_with(&["SubClassOf(:H :A)"]),
        abox_with(&["SubClassOf(:H :A)", "SubClassOf(:I :N)"]),
        abox_with(&["SubClassOf(:I :N)", "DisjointClasses(:H :N)"]),
        abox_with(&[
            "SubClassOf(:I :N)",
            "EquivalentClasses(:J ObjectSomeValuesFrom(:p :N))",
        ]),
        abox_with(&[
            "SubClassOf(:L :M)",
            "SubClassOf(ObjectIntersectionOf(:K :M) :B)",
        ]),
        abox_with(&["SubClassOf(:L :M)", "DisjointClasses(:M :A)"]),
        abox_with(&["SubClassOf(owl:Thing :L)"]),
        abox_with(&["SubClassOf(owl:Thing :L)", "SubClassOf(:M owl:Nothing)"]),
        abox_with(&["SubClassOf(ObjectSomeValuesFrom(:p owl:Thing) :M)"]),
        abox_with(&["SubClassOf(ObjectSomeValuesFrom(:p owl:Thing) owl:Nothing)"]),
        ABOX.to_string(),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    for threads in [1, 4] {
        let start = patched_invalidations();
        let (norm, ix) = index_sequence(ABOX, &steps, threads);
        assert_eq!(norm, steps.len() - 1, "{threads}: the edits patch");
        assert_eq!(ix, norm, "{threads}: every patched state patches the index");
        assert_eq!(
            patched_invalidations() - start,
            ix,
            "{threads}: every patched index gives the invalidation its changes"
        );
    }
}

/// Randomized edits of class axioms over random assertions, keys and individuals, at
/// one and four threads, each compared with a fresh run, a counted build of the index
/// and a comparison of the index before and after its patch.
#[test]
fn randomized_class_edits_beside_individuals_match_a_fresh_run() {
    let _check = retained_norm::Scoped::set(&index::CHECK_CHANGED, true);
    let mut read = 0;
    for seed in 0..8u64 {
        let mut g = Gen(seed.wrapping_add(0xab0c));
        let mut head = String::from(
            "HasKey(:C3 (:p0) ())\nHasKey(:C5 () (:d))\nDifferentIndividuals(:i2 :i3)\nSubClassOf(:C6 ObjectSomeValuesFrom(:p0 ObjectOneOf(:i5)))\nDataPropertyAssertion(:d :i4 \"1\"^^xsd:integer)\nDataPropertyAssertion(:d :i6 \"1\"^^xsd:integer)",
        );
        for i in 0..8 {
            head.push_str(&format!(
                "\nClassAssertion(:C{} :i{i})\nObjectPropertyAssertion(:p{} :i{i} :i{})",
                g.next(8),
                g.next(2),
                g.next(8)
            ));
        }
        if seed % 2 == 0 {
            head.push_str("\nSameIndividual(:i0 :i1)");
        }
        let mut held: Vec<String> = (0..16).map(|_| g.axiom()).collect();
        let body = |held: &[String]| {
            let mut v: Vec<&String> = held.iter().collect();
            v.sort();
            v.dedup();
            let v: Vec<&str> = v.into_iter().map(String::as_str).collect();
            format!("{head}\n{}", v.join("\n"))
        };
        let base = body(&held);
        let mut steps = Vec::new();
        for _ in 0..6 {
            for _ in 0..=g.next(3) {
                if !held.is_empty() && g.next(2) == 0 {
                    let i = g.next(held.len() as u64) as usize;
                    held.remove(i);
                } else {
                    held.push(g.axiom());
                }
            }
            steps.push(body(&held));
        }
        steps.dedup();
        for threads in [1, 4] {
            let mut sat = Saturation::new();
            let mut last = distinct(&base);
            let refs: Vec<&AxiomKind> = last.iter().collect();
            sat.classify(&refs, None, &lim(threads)).unwrap();
            for step in &steps {
                let now = distinct(step);
                let before = patched_invalidations();
                edit(&mut sat, &last, &now, threads);
                if patched_invalidations() > before {
                    read += 1;
                    let (after, ix_after) = (patches(), index_patches());
                    oracle(&mut sat, &now);
                    retained_norm::PATCHES.with(|c| c.set(after));
                    retained_norm::INDEX_PATCHES.with(|c| c.set(ix_after));
                }
                last = now;
            }
        }
    }
    assert!(
        read > 16,
        "the edits read their changes from the patch ({read})"
    );
}

/// An edit beside individuals that the index patch does not cover, here one with a new
/// role, leaves the last index as it was, and the run compares it with the new one and
/// stays incremental.
#[test]
fn an_uncovered_edit_beside_individuals_compares_the_untouched_index() {
    let (mut sat, warm) = kept(ABOX);
    let now = kinds(&abox_with(&[
        "SubClassOf(:H :A)",
        "SubClassOf(:L ObjectSomeValuesFrom(:q :A))",
    ]));
    let (ix, read) = (index_patches(), patched_invalidations());
    let handed = retained_norm::HANDBACKS.with(|c| c.get());
    let compares = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let out = admission_test::with_hook(
        {
            let compares = compares.clone();
            move |p| {
                if matches!(p, admission_test::Point::CompareAdmit { .. }) {
                    compares.set(compares.get() + 1);
                }
            }
        },
        || edit_with(&mut sat, &warm, &now, &lim(1)),
    )
    .unwrap();
    let refs: Vec<&AxiomKind> = now.iter().collect();
    let fresh = Saturation::new().classify(&refs, None, &lim(1)).unwrap();
    assert_eq!(out.taxonomy, fresh.taxonomy);
    assert_eq!(out.consistent, fresh.consistent);
    assert_eq!(
        retained_norm::HANDBACKS.with(|c| c.get()),
        handed + 1,
        "the build hands the last index back"
    );
    assert_eq!(compares.get(), 1, "the run compares the two indexes");
    assert!(
        out.stats.incremental,
        "the run compares and keeps its contexts"
    );
    assert_eq!(index_patches(), ix, "the uncovered edit does not patch");
    assert_eq!(patched_invalidations(), read);
    // the edits after it patch again
    patched_steps(
        &mut sat,
        now,
        &[
            abox_with(&[
                "SubClassOf(:H :A)",
                "SubClassOf(:L ObjectSomeValuesFrom(:q :A))",
                "SubClassOf(:I :H)",
            ]),
            abox_with(&["SubClassOf(:L ObjectSomeValuesFrom(:q :A))"]),
        ],
    );
}

/// An index patch beside individuals that misses once it has changed the index leaves
/// neither the changes nor an untouched index, so the run starts again with the answer
/// of a fresh run, and the edits after it patch.
#[test]
fn a_patch_that_misses_beside_individuals_starts_again() {
    let (mut sat, warm) = kept(ABOX);
    let now = kinds(&abox_with(&["SubClassOf(:H :A)", "SubClassOf(:I :N)"]));
    let _miss = retained_norm::Scoped::set(&index::PATCH_MISS, true);
    let read = patched_invalidations();
    let out = edit_with(&mut sat, &warm, &now, &lim(1)).unwrap();
    assert!(
        !index::PATCH_MISS.with(|c| c.get()),
        "the patch ran to its end"
    );
    let refs: Vec<&AxiomKind> = now.iter().collect();
    let fresh = Saturation::new().classify(&refs, None, &lim(1)).unwrap();
    assert_eq!(out.taxonomy, fresh.taxonomy);
    assert_eq!(out.consistent, fresh.consistent);
    assert!(!out.stats.incremental, "the run starts again");
    assert_eq!(patched_invalidations(), read);
    let next = kinds(&abox_with(&["SubClassOf(:I :N)"]));
    edit(&mut sat, &now, &next, 1);
    patched_steps(
        &mut sat,
        next,
        &[
            abox_with(&["SubClassOf(:I :N)", "DisjointClasses(:H :N)"]),
            ABOX.to_string(),
        ],
    );
}

/// A cancellation after the index patch beside individuals, before the kept contexts
/// are invalidated, stops the run, and the edits after it match a fresh run.
#[test]
fn a_stop_after_the_patch_beside_individuals_starts_again() {
    let (mut sat, warm) = kept(ABOX);
    let now = kinds(&abox_with(&["SubClassOf(:H :A)", "SubClassOf(:I :N)"]));
    let stop = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let limits = Limits {
        cancelled: Some({
            let flag = flag.clone();
            std::sync::Arc::new(move || flag.load(Ordering::SeqCst))
        }),
        ..lim(1)
    };
    let out = admission_test::with_hook(
        {
            let (stop, flag) = (stop.clone(), flag.clone());
            move |p| {
                if matches!(p, admission_test::Point::PatchedAdmit { .. }) {
                    stop.set(true);
                    flag.store(true, Ordering::SeqCst);
                }
            }
        },
        || edit_with(&mut sat, &warm, &now, &limits),
    );
    assert!(stop.get(), "the run reached the patched admission");
    assert!(matches!(out, Err(Error::Cancelled)), "{:?}", out.err());
    edit(&mut sat, &warm, &now, 1);
    let next = kinds(&abox_with(&["SubClassOf(:I :N)"]));
    edit(&mut sat, &now, &next, 1);
    patched_steps(
        &mut sat,
        next,
        &[abox_with(&["SubClassOf(:I :N)", "SubClassOf(:J :I)"])],
    );
}

/// A cancellation during the index build of an edit beside individuals that the patch
/// does not cover, after the build has handed the last index back, stops the run with
/// neither the handed index nor a list left behind, and the edits after it match a
/// fresh run.
#[test]
fn a_stop_after_the_handback_leaves_no_index_behind() {
    let (mut sat, warm) = kept(ABOX);
    let now = kinds(&abox_with(&[
        "SubClassOf(:H :A)",
        "SubClassOf(:L ObjectSomeValuesFrom(:q :A))",
    ]));
    let handed = retained_norm::HANDBACKS.with(|c| c.get());
    let taken = retained_norm::HANDBACKS_TAKEN.with(|c| c.get());
    // the stop comes at the first poll after the handback and before the run takes
    // what its build left
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(move || {
            retained_norm::HANDBACKS.with(|c| c.get()) > handed
                && retained_norm::HANDBACKS_TAKEN.with(|c| c.get()) == taken
        })),
        ..lim(1)
    };
    let out = edit_with(&mut sat, &warm, &now, &limits);
    assert!(matches!(out, Err(Error::Cancelled)), "{:?}", out.err());
    assert_eq!(retained_norm::HANDBACKS.with(|c| c.get()), handed + 1);
    assert!(sat.patch_changed.is_none() && sat.patch_back.is_none());
    assert!(sat.patch_ix.is_none());
    edit(&mut sat, &warm, &now, 1);
    let next = kinds(&abox_with(&[
        "SubClassOf(:H :A)",
        "SubClassOf(:L ObjectSomeValuesFrom(:q :A))",
        "SubClassOf(:I :H)",
    ]));
    edit(&mut sat, &now, &next, 1);
    let read = patched_invalidations();
    edit(&mut sat, &next, &now, 1);
    assert_eq!(
        patched_invalidations(),
        read + 1,
        "the edits after it patch"
    );
}

/// A cancellation at a poll inside the tracked invalidation of a run that read its
/// changes from the index patch stops the run, and the edits after it match a fresh
/// run.
#[test]
fn a_stop_inside_the_tracked_invalidation_starts_again() {
    let mut body = String::from(ABOX);
    for i in 0..240 {
        body.push_str(&format!("\nSubClassOf(:Z{} :Z{i})", i + 1));
    }
    body.push_str("\nSubClassOf(:A :Z240)\nClassAssertion(:Z0 :g)");
    let (mut sat, warm) = kept(&body);
    // the edit removes the warm-up's `SubClassOf(:H :A)`, so it is not additive and
    // takes the tracked invalidation rather than differential additive EL+ saturation,
    // and it adds an axiom over a class that no chained context holds, so the
    // invalidation reads every subsumer of every context
    let now = kinds(&format!("{body}\nSubClassOf(:L :Q)"));
    let gone = kinds("SubClassOf(:H :A)");
    assert!(
        warm.contains(&gone[0]) && !now.contains(&gone[0]),
        "the edit removes an axiom"
    );
    let entered = retained_norm::DIFF_ADDITIVE_ENTERED.with(|c| c.get());
    let polls = retained_norm::EL_INVALIDATE_POLLS.with(|c| c.get());
    let read = patched_invalidations();
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(move || {
            retained_norm::EL_INVALIDATE_POLLS.with(|c| c.get()) > polls
        })),
        ..lim(1)
    };
    let out = edit_with(&mut sat, &warm, &now, &limits);
    assert_eq!(
        patched_invalidations(),
        read + 1,
        "the run read its changes from the patch"
    );
    assert!(
        retained_norm::EL_INVALIDATE_POLLS.with(|c| c.get()) > polls,
        "the invalidation polled"
    );
    assert!(matches!(out, Err(Error::Cancelled)), "{:?}", out.err());
    assert_eq!(
        retained_norm::DIFF_ADDITIVE_ENTERED.with(|c| c.get()),
        entered,
        "the stopped run took the tracked invalidation, not differential saturation"
    );
    edit(&mut sat, &warm, &now, 1);
    let next = kinds(&format!("{body}\nSubClassOf(:L :Q)\nSubClassOf(:Q :H)"));
    edit(&mut sat, &now, &next, 1);
    let read = patched_invalidations();
    edit(&mut sat, &next, &now, 1);
    assert_eq!(
        patched_invalidations(),
        read + 1,
        "the edits after it patch"
    );
}

/// The walk that [`patchable`] reads gives what the signature checks it replaces gave,
/// over axioms of every kind that the tests and the randomized edits use (roadmap item
/// 1365, checklist line 8).
#[test]
fn the_entity_walk_matches_the_signature_checks() {
    let body = format!(
        "{ABOX}\n{BASE}\n{}\nSubClassOf(:A ObjectHasSelf(:p))\nSubClassOf(:A DataSomeValuesFrom(:d xsd:integer))\n\
         SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :B))\nSubClassOf(:A DataHasValue(owl:bottomDataProperty \"x\"))\n\
         ClassAssertion(:A _:x)\nObjectPropertyAssertion(:p _:x :a)\nSubObjectPropertyOf(:p :q)\nDeclaration(DataProperty(:d2))\n\
         Declaration(NamedIndividual(:z))\nDeclaration(Class(:Q))\nSubClassOf(:A ObjectHasValue(:p :y))\n\
         NegativeObjectPropertyAssertion(:p :a :b)\nNegativeDataPropertyAssertion(:d :a \"1\"^^xsd:integer)\n\
         DataPropertyDomain(:d :A)\nAnnotationAssertion(rdfs:label :A \"a\")\nSubClassOf(:A DataHasValue(:d \"s\"))\n\
         SubClassOf(:A DataHasValue(:d \"s\"@en))",
        chain_body(3)
    );
    let mut n = 0;
    for k in kinds(&body) {
        let m = Mentions::of(&k);
        assert_eq!(
            (m.self_restriction, m.individual_or_key, m.data(&k)),
            mentions_by_signature(&k),
            "{k:?}"
        );
        n += 1;
    }
    assert!(n > 40, "{n}");
}

fn handbacks() -> usize {
    retained_norm::HANDBACKS.with(|c| c.get())
}

#[test]
fn declared_individual_and_assertion_keep_independent_counts() {
    for threads in [1, 4] {
        let (mut sat, mut before) = kept(BASE);
        let name = NamedIndividual::new("urn:norm:z");
        let b = Class::new("urn:norm:B");
        for (declared, asserted) in [
            (true, false),
            (true, true),
            (true, false),
            (false, false),
            (true, false),
            (true, true),
            (false, true),
            (false, false),
        ] {
            let mut lines = vec!["SubClassOf(:H :A)"];
            if declared {
                lines.push("Declaration(NamedIndividual(:z))");
            }
            if asserted {
                lines.push("ClassAssertion(:B :z)");
            }
            let now = kinds(&with(&lines));
            edit(&mut sat, &before, &now, threads);
            let (counts, exact) = sat.retained_norm.as_ref().unwrap().individual_counts();
            assert!(exact);
            assert_eq!(
                counts.iter().sum::<u32>(),
                u32::from(declared) + u32::from(asserted)
            );
            let names = |present: bool| if present { vec![name.clone()] } else { vec![] };
            for _ in 0..2 {
                assert_eq!(
                    sat.describe(&Class::thing()).unwrap().instances,
                    names(declared || asserted)
                );
                assert_eq!(sat.describe(&b).unwrap().instances, names(asserted));
            }
            let mut types = vec![Class::thing()];
            if asserted {
                types.extend([b.clone(), Class::new("urn:norm:C")]);
            }
            let expected: Vec<_> = names(declared || asserted)
                .into_iter()
                .map(|n| (n, sorted(&types)))
                .collect();
            let actual: Vec<_> = sat
                .realization()
                .unwrap()
                .types
                .into_iter()
                .map(|(n, cs)| (n, sorted(&cs)))
                .collect();
            assert_eq!(actual, expected);
            let mut visited = Vec::new();
            assert_eq!(
                sat.visit_realization(&mut |n, cs| {
                    let mut cs: Vec<_> = cs.map(Class::new).collect();
                    cs.sort();
                    cs.dedup();
                    visited.push((NamedIndividual::new(n), cs));
                    true
                }),
                Some(Some(true))
            );
            assert_eq!(visited, expected);
            before = now;
        }
    }
}

#[test]
fn declared_individual_removal_before_an_unrooted_disjunction() {
    let declaration = "Declaration(NamedIndividual(:z))";
    for threads in [1, 4] {
        for counting in [false, true] {
            let limits = Limits {
                rooted: false,
                bounds: false,
                counting,
                ..lim(threads)
            };
            let (mut sat, warm) = kept(BASE);
            let now = kinds(&with(&["SubClassOf(:H :A)", declaration]));
            edit_with(&mut sat, &warm, &now, &limits).unwrap();
            edit_with(&mut sat, &now, &warm, &limits).unwrap();
            let mut lines = vec!["SubClassOf(:H :A)", "SubClassOf(:P ObjectUnionOf(:Q :R))"];
            if counting {
                lines.push("SubClassOf(:X ObjectMaxCardinality(2 :t :A))");
            }
            let dl = kinds(&with(&lines));
            let out = edit_with(&mut sat, &warm, &dl, &limits).unwrap();
            let refs: Vec<_> = dl.iter().collect();
            let fresh = Saturation::new().classify(&refs, None, &limits).unwrap();
            assert_eq!(out.stats.tier, fresh.stats.tier);
            assert_eq!(out.complete, fresh.complete);
            assert_eq!(out.taxonomy, fresh.taxonomy);
        }
    }
    let d = kinds(declaration);
    assert!(!tier_neutral(&d[0]));
    assert!(!horn_neutral(&d[0]));
}

/// Assertion edits over a base with individuals, keys and data patch the normalized
/// axioms and the index, give the individuals that go, and invalidate the kept contexts
/// by the expressions the patch gives, at one and four threads (roadmap item 1365).
#[test]
fn assertion_edits_patch_the_index_and_give_their_changes() {
    let steps = [
        abox_with(&["ClassAssertion(:B :g)"]),
        abox_with(&["Declaration(NamedIndividual(:z))"]),
        abox_with(&["Declaration(NamedIndividual(:z))", "ClassAssertion(:B :z)"]),
        abox_with(&["Declaration(NamedIndividual(:z))"]),
        ABOX.to_string(),
        abox_with(&["Declaration(NamedIndividual(:z))"]),
        abox_with(&["Declaration(NamedIndividual(:z))", "ClassAssertion(:B :z)"]),
        abox_with(&["ClassAssertion(:B :z)"]),
        ABOX.to_string(),
        abox_with(&["ClassAssertion(:B :g)", "ObjectPropertyAssertion(:p :g :a)"]),
        abox_with(&["ObjectPropertyAssertion(:p :g :a)", "SameIndividual(:g :h)"]),
        abox_with(&[
            "SameIndividual(:g :h)",
            "DifferentIndividuals(:g :c)",
            "NegativeObjectPropertyAssertion(:p :h :a)",
        ]),
        abox_with(&["Declaration(NamedIndividual(:z))", "SameIndividual(:g :g)"]),
        abox_with(&[
            "ClassAssertion(ObjectSomeValuesFrom(:p ObjectOneOf(:c)) :g)",
            "SubClassOf(:H ObjectHasValue(:p :k))",
        ]),
        abox_with(&["ClassAssertion(:N :g)", "ClassAssertion(:H :k)"]),
        abox_with(&["ClassAssertion(:A :c)"]),
        abox_with(&["DifferentIndividuals(:a :b)"]),
        abox_with(&["ClassAssertion(:B :g)"]),
        ABOX.to_string(),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    for threads in [1, 4] {
        let (start, back) = (patched_invalidations(), handbacks());
        let (norm, ix) = index_sequence(ABOX, &steps, threads);
        assert_eq!(norm, steps.len() - 1, "{threads}: the edits patch");
        assert_eq!(ix, norm, "{threads}: every patched state patches the index");
        assert_eq!(
            patched_invalidations() - start,
            ix,
            "{threads}: every patched index gives the invalidation its changes"
        );
        assert_eq!(handbacks(), back, "{threads}: no index goes back");
    }
}

/// The first individual of a base without individuals and the last one patch the index,
/// and the run tracks individuals from the changes the patch gives.
#[test]
fn the_first_and_the_last_individual_patch_the_index() {
    let steps = [
        with(&["SubClassOf(:H :A)"]),
        with(&["SubClassOf(:H :A)", "ClassAssertion(:A :a)"]),
        with(&["ClassAssertion(:A :a)", "ObjectPropertyAssertion(:r :a :b)"]),
        with(&["ObjectPropertyAssertion(:r :a :b)", "ClassAssertion(:C :b)"]),
        BASE.to_string(),
        with(&["ClassAssertion(:D :a)"]),
        BASE.to_string(),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    for threads in [1, 4] {
        let start = patched_invalidations();
        let (norm, ix) = index_sequence(BASE, &steps, threads);
        assert_eq!(norm, steps.len() - 1, "{threads}: the edits patch");
        assert_eq!(ix, norm, "{threads}: every patched state patches the index");
        assert_eq!(
            patched_invalidations() - start,
            6,
            "{threads}: the edits that name an individual read their changes"
        );
    }
}

/// Assertions over a role with a range, whose restriction then has the individual as its
/// successor, and class axioms over the same restriction patch the index in every order
/// in which the two come and go (roadmap item 1365).
#[test]
fn assertions_over_a_ranged_role_patch_the_index() {
    let base = abox_with(&[
        "ObjectPropertyRange(:q :B)",
        "ObjectPropertyRange(:q2 :R)",
        "SubObjectPropertyOf(:q2 :q)",
        "ObjectPropertyAssertion(:q :a :c)",
    ]);
    let plus = |ls: &[&str]| format!("{base}\n{}", ls.join("\n"));
    let class = "SubClassOf(:H ObjectHasValue(:q :c))";
    let other = "SubClassOf(:H ObjectHasValue(:q :f))";
    let told = "ObjectPropertyAssertion(:q :e :f)";
    let again = "ClassAssertion(ObjectHasValue(:q :f) :a)";
    let below = "ObjectPropertyAssertion(:q2 :e :f)";
    // The explicit type and the range of the assertion both tell :f the
    // same subsumer. Move between them in one edit, then keep both and
    // drop just the explicit type while the range still holds.
    let explicit = "ClassAssertion(:B :f)";
    let without = base.replace("\nObjectPropertyAssertion(:q :a :c)", "");
    let steps = [
        plus(&["SubClassOf(:H :A)"]),
        plus(&[class]),
        plus(&[explicit]),
        plus(&[told]),
        plus(&[explicit]),
        plus(&[explicit, told]),
        plus(&[told]),
        plus(&[told, again, other]),
        plus(&[again, other]),
        plus(&[other]),
        plus(&[other, told, below]),
        plus(&[below]),
        plus(&[]),
        plus(&[class]),
        format!("{without}\n{class}"),
        without.clone(),
        plus(&[told, other]),
        plus(&["ObjectPropertyAssertion(:q :c :c)", "SameIndividual(:c :f)"]),
        base.clone(),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    for threads in [1, 4] {
        let back = handbacks();
        let (norm, ix) = index_sequence(&base, &steps, threads);
        assert_eq!(norm, steps.len() - 1, "{threads}: the edits patch");
        assert_eq!(ix, norm, "{threads}: every patched state patches the index");
        assert_eq!(handbacks(), back, "{threads}: no index goes back");
    }
}

/// The first individual beside negative self restrictions closes loops on individuals,
/// which the last index did not, and the last individual ends that. Both edits patch
/// the index, in whichever order the restriction and the individual come (roadmap item
/// 1259).
#[test]
fn the_first_individual_beside_self_restrictions_patches_the_index() {
    let neg = "SubClassOf(ObjectHasSelf(:s) :S)";
    let link = "SubClassOf(:N ObjectSomeValuesFrom(:r ObjectIntersectionOf(:M ObjectOneOf(:n))))";
    let one = "SubClassOf(:N ObjectOneOf(:n))";
    let mk = |ls: &[&str]| with(&[&["SubClassOf(:H :A)"], ls].concat());
    let steps = [
        mk(&[neg]),
        mk(&[neg, "ClassAssertion(:A :a)"]),
        mk(&[
            neg,
            "ClassAssertion(:A :a)",
            "ObjectPropertyAssertion(:r :a :a)",
        ]),
        mk(&[neg]),
        mk(&[neg, link, one]),
        mk(&[neg, link]),
        mk(&[link, one]),
        mk(&[neg, link, one]),
        mk(&[neg, link, one, "ClassAssertion(:N :b)"]),
        mk(&[link, one, "ClassAssertion(:N :b)"]),
        mk(&[neg, one, "ClassAssertion(:N :b)"]),
        mk(&[]),
        mk(&[neg, link, one, "ClassAssertion(:N :b)"]),
        mk(&[neg]),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    for threads in [1, 4] {
        let back = handbacks();
        let (norm, ix) = index_sequence(BASE, &steps, threads);
        assert_eq!(norm, steps.len() - 1, "{threads}: the edits patch");
        assert_eq!(ix, norm, "{threads}: every patched state patches the index");
        assert_eq!(handbacks(), back, "{threads}: no index goes back");
    }
}

/// Self restrictions on both sides, over subroles, a reflexive role, a chain, an empty
/// role and a role with a range, patch the index as they come and go, and the kept runs
/// reach every loop that one of them reads (roadmap item 1259).
#[test]
fn self_restriction_edits_patch_the_index_and_reach_the_loops() {
    let base = with(&[
        "SubObjectPropertyOf(:r2 :r)",
        "ReflexiveObjectProperty(:refl)",
        "SubObjectPropertyOf(:refl :above)",
        "SubObjectPropertyOf(ObjectPropertyChain(:r :r) :t)",
        "SubObjectPropertyOf(:e owl:bottomObjectProperty)",
        "ObjectPropertyRange(:g :R)",
        "SubClassOf(:K ObjectHasSelf(:r2))",
        "SubClassOf(:K2 :K)",
        "SubClassOf(:U ObjectSomeValuesFrom(:t :K2))",
        "SubClassOf(ObjectSomeValuesFrom(:t :S) :V)",
    ]);
    let mk = |ls: &[&str]| format!("{base}\n{}", ls.join("\n"));
    let above = "SubClassOf(ObjectHasSelf(:s) :S)";
    let twice = "SubClassOf(ObjectIntersectionOf(:K ObjectHasSelf(:s)) :S2)";
    let chain = "SubClassOf(ObjectHasSelf(:t) :T)";
    let refl = "SubClassOf(ObjectHasSelf(:above) :W)";
    let empty = "SubClassOf(:X ObjectHasSelf(:e))";
    let ranged = "SubClassOf(:Y ObjectHasSelf(:g))";
    let both = "EquivalentClasses(:Z ObjectHasSelf(:g))";
    let filler = "SubClassOf(ObjectSomeValuesFrom(:t ObjectHasSelf(:s)) :V2)";
    let steps = [
        mk(&[above]),
        mk(&[above, twice]),
        mk(&[twice]),
        mk(&[twice, chain]),
        mk(&[chain, refl]),
        mk(&[refl, empty, ranged]),
        mk(&[ranged, both]),
        mk(&[both]),
        mk(&[filler]),
        mk(&[filler, above, "SubClassOf(:B ObjectHasSelf(:r))"]),
        mk(&["SubClassOf(:B ObjectHasSelf(:r))"]),
        mk(&[]),
        mk(&[above, twice, chain, refl, empty, ranged, both, filler]),
        mk(&["ClassAssertion(:K :a)", above]),
        mk(&["ClassAssertion(:K :a)", chain]),
        mk(&[]),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    for threads in [1, 4] {
        let (start, back) = (patched_invalidations(), handbacks());
        let (norm, ix) = index_sequence(&base, &steps, threads);
        assert_eq!(norm, steps.len() - 1, "{threads}: the edits patch");
        assert_eq!(ix, norm, "{threads}: every patched state patches the index");
        assert!(
            patched_invalidations() - start >= steps.len() - 1,
            "{threads}: the edits read their changes from the patch"
        );
        assert_eq!(handbacks(), back, "{threads}: no index goes back");
    }
}

/// An edit of a self restriction clears the contexts with a loop that it reads and those
/// that link to them, and keeps the others.
#[test]
fn a_self_restriction_edit_clears_only_the_loops_it_reads() {
    let mut base = String::from(
        "SubObjectPropertyOf(:r :s)\nSubClassOf(:K ObjectHasSelf(:r))\nSubClassOf(:K2 :K)\n\
         SubClassOf(:U ObjectSomeValuesFrom(:p :K2))\nSubClassOf(:O ObjectHasSelf(:q))\n\
         SubClassOf(:F0 :S)",
    );
    for i in 0..200 {
        base.push_str(&format!("\nSubClassOf(:F{} :F{i})", i + 1));
    }
    for individual in ["", "\nClassAssertion(:F3 :a)"] {
        let base = format!("{base}{individual}");
        for threads in [1, 4] {
            let (mut sat, warm) = kept(&base);
            let now = kinds(&format!(
                "{base}\nSubClassOf(:H :A)\nSubClassOf(ObjectHasSelf(:s) :S)"
            ));
            for (from, to) in [(&warm, &now), (&now, &warm), (&warm, &now)] {
                let out = edit_with(&mut sat, from, to, &lim(threads)).unwrap();
                assert!(out.stats.incremental);
                // `:K`, `:K2` and `:U`
                assert_eq!(out.stats.cleared, 3, "{threads}: {individual:?}");
                let refs: Vec<&AxiomKind> = to.iter().collect();
                let fresh = Saturation::new()
                    .classify(&refs, None, &lim(threads))
                    .unwrap();
                assert_eq!(out.taxonomy, fresh.taxonomy);
            }
        }
    }
}

/// A self restriction over a role that no axiom named before leaves the index to a
/// build, and the run compares the two.
#[test]
fn a_self_restriction_over_a_new_role_compares_the_indexes() {
    for individual in ["SubClassOf(:I :A)", "ClassAssertion(:A :a)"] {
        let base = with(&["SubClassOf(ObjectHasSelf(:s) :S)", individual]);
        let (mut sat, warm) = kept(&base);
        let mut last = warm;
        let back = handbacks();
        for body in [
            format!("{base}\nSubClassOf(ObjectHasSelf(:new) :S)"),
            format!(
                "{base}\nSubClassOf(ObjectHasSelf(:new) :S)\nSubClassOf(:A ObjectHasSelf(:new))"
            ),
            format!(
                "{base}\nSubClassOf(:A ObjectHasSelf(:newer))\nSubClassOf(ObjectHasSelf(:newer) :S)"
            ),
            base.clone(),
        ] {
            let now = kinds(&body);
            edit(&mut sat, &last, &now, 1);
            last = now;
        }
        assert_eq!(handbacks() - back, 2, "a new role hands the index back");
    }
}

/// The scans that find the loops of changed self restrictions tick at each entry of a wide
/// row, so that a stop is seen inside it.
#[test]
fn wide_self_restriction_scans_poll_inside_a_row() {
    let n = 3 * POLL_INVALIDATE as u32;
    // one role below every other, none of which changed but the last
    let roles = index::Roles {
        sup: vec![(0..n).collect()],
        ..index::Roles::default()
    };
    let run = |stop_at: usize| {
        let mut done = 0usize;
        let out = loop_roles(&roles, &[n - 1], &mut |work| {
            assert_eq!(work, 1, "no row is charged at once");
            done += work;
            if done >= stop_at {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        });
        (out, done)
    };
    let (marks, all) = run(usize::MAX);
    assert!(marks.unwrap().has(0));
    assert!(all > n as usize);
    let (stopped, done) = run(POLL_INVALIDATE);
    assert!(matches!(stopped, Err(Error::Cancelled)));
    assert_eq!(done, POLL_INVALIDATE);

    // long lists that agree but for the ends
    let a: Vec<(u32, Ex)> = (0..n).map(|r| (r / 2, r)).collect();
    let mut b = a[1..].to_vec();
    b.push((n, 0));
    let mut done = 0usize;
    let roles = index::changed_selfs(&a, &b, &mut |work| {
        assert_eq!(work, 1);
        done += work;
        Ok::<(), Error>(())
    });
    assert_eq!(roles.unwrap(), [0, n]);
    assert!(done >= a.len());
    let mut done = 0usize;
    let stopped = index::changed_selfs(&a, &b, &mut |work| {
        done += work;
        if done >= POLL_INVALIDATE {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    });
    assert!(matches!(stopped, Err(Error::Cancelled)));
    assert_eq!(done, POLL_INVALIDATE);
    let none = index::changed_selfs(&a, &a, &mut |_| Ok::<(), Error>(()));
    assert!(none.unwrap().is_empty());
    let polls = std::cell::Cell::new(0);
    let same = index::slice_eq_with_poll(&a, &a, &mut 0, &|| {
        polls.set(polls.get() + 1);
        Ok::<(), Error>(())
    });
    assert!(same.unwrap());
    assert_eq!(polls.get(), 3);
}

/// A stop at each poll of the invalidation of a self restriction edit, over a context
/// with thousands of loops, leaves the next runs with the answers of fresh ones, whether
/// the index patches or the run compares two indexes.
#[test]
fn a_stop_inside_a_self_restriction_invalidation_starts_again() {
    let wide = POLL_INVALIDATE / 4 + 8;
    let mut body = format!("SubObjectPropertyOf(:q{} :s)", wide - 1);
    for i in 0..12 {
        body.push_str(&format!("\nSubClassOf(:Below{i} :K)"));
    }
    for i in 0..wide {
        body.push_str(&format!("\nSubClassOf(:K ObjectHasSelf(:q{i}))"));
    }
    // a role that the index holds patches it, and a new one compares
    for (role, compared) in [("s", 0), ("new", 1)] {
        let (mut sat, warm) = kept(&body);
        let now = kinds(&format!(
            "{body}\nSubClassOf(ObjectHasSelf(:{role}) :S)\nSubClassOf(:K ObjectHasSelf(:{role}))"
        ));
        let start = retained_norm::EL_INVALIDATE_POLLS.with(|c| c.get());
        let back = handbacks();
        edit(&mut sat, &warm, &now, 1);
        assert_eq!(handbacks() - back, compared, "{role}");
        let polls = retained_norm::EL_INVALIDATE_POLLS.with(|c| c.get()) - start;
        assert!(polls >= 2, "{role}: the invalidation polls ({polls})");
        for at in [1, polls] {
            let (mut sat, warm) = kept(&body);
            let start = retained_norm::EL_INVALIDATE_POLLS.with(|c| c.get());
            let limits = Limits {
                cancelled: Some(std::sync::Arc::new(move || {
                    retained_norm::EL_INVALIDATE_POLLS.with(|c| c.get()) >= start + at
                })),
                ..lim(1)
            };
            let out = edit_with(&mut sat, &warm, &now, &limits);
            assert!(matches!(out, Err(Error::Cancelled)), "{:?}", out.err());
            edit(&mut sat, &warm, &now, 1);
            edit(&mut sat, &now, &warm, 1);
            edit(&mut sat, &warm, &now, 1);
        }
    }
}

/// A budget that refuses the index patch of a self restriction edit and a stop inside it
/// leave the next runs with the answers of fresh ones.
#[test]
fn a_refused_or_stopped_self_restriction_patch_starts_again() {
    let base = with(&["SubClassOf(:K ObjectHasSelf(:r))", "ClassAssertion(:K :a)"]);
    let mut wide = base.clone();
    for i in 0..29 {
        wide.push_str(&format!(
            "\nSubClassOf(ObjectIntersectionOf(ObjectHasSelf(:s) :M{i}) :N{i})\nObjectPropertyAssertion(:r :a :i{i})"
        ));
    }
    let now = kinds(&wide);
    for refuse in [true, false] {
        let (mut sat, warm) = kept(&base);
        let start = index_patches();
        if refuse {
            let _refuse = retained_norm::Scoped::set(&index::PATCH_REFUSE, true);
            edit(&mut sat, &warm, &now, 1);
            assert!(!index::PATCH_REFUSE.with(|c| c.get()));
        } else {
            let _polls = retained_norm::Scoped::set(&index::PATCH_POLLS, 0);
            let limits = Limits {
                cancelled: Some(std::sync::Arc::new(|| {
                    index::PATCH_POLLS.with(|c| c.get()) >= 1
                })),
                ..lim(1)
            };
            let out = edit_with(&mut sat, &warm, &now, &limits);
            assert!(matches!(out, Err(Error::Cancelled)), "{:?}", out.err());
            edit(&mut sat, &warm, &now, 1);
        }
        assert_eq!(index_patches(), start, "no patch ended");
        let then = kinds(&base);
        edit(&mut sat, &now, &then, 1);
        edit(&mut sat, &then, &now, 1);
    }
}

/// Over a base whose index the patch does not cover, here one with a top role, an
/// assertion edit patches the normalized axioms and builds the index, as a class edit
/// does there.
#[test]
fn assertion_edits_beside_a_top_role_patch_the_state_and_build_the_index() {
    let base = abox_with(&["SubClassOf(:A ObjectSomeValuesFrom(owl:topObjectProperty :B))"]);
    let (mut sat, warm) = kept(&base);
    let mut last = warm;
    for l in [
        "ClassAssertion(:B :g)",
        "ObjectPropertyAssertion(:p :g :a)",
        "SameIndividual(:g :c)",
    ] {
        let now = kinds(&format!("{base}\nSubClassOf(:H :A)\n{l}"));
        let (norm, ix) = (patches(), index_patches());
        edit(&mut sat, &last, &now, 1);
        assert_eq!(patches() - norm, 1, "{l}: the state patches");
        assert_eq!(index_patches(), ix, "{l}: the index is built");
        last = now;
    }
}

impl Gen {
    /// An assertion over the individuals `:i0` to `:i9`, the unranged roles `:p0` and
    /// `:p1`, and the ranged role `:p2`.
    fn assertion(&mut self) -> String {
        let i = self.next(10);
        let j = (i + 1 + self.next(9)) % 10;
        match self.next(6) {
            0 | 1 => format!("ClassAssertion(:C{} :i{i})", self.next(8)),
            2 => format!("ObjectPropertyAssertion(:p{} :i{i} :i{j})", self.next(3)),
            3 => format!("SameIndividual(:i{i} :i{j})"),
            4 => format!("DifferentIndividuals(:i{i} :i{j})"),
            _ => format!(
                "ClassAssertion(ObjectHasValue(:p{} :i{j}) :i{i})",
                self.next(2)
            ),
        }
    }
}

/// Randomized edits of assertions and class axioms beside keys, data and a ranged role,
/// at one and four threads, each compared with a fresh run, the instances it answers, a
/// counted build of the index and a comparison of the index before and after its patch.
#[test]
fn randomized_assertion_edits_match_a_fresh_run() {
    let _check = retained_norm::Scoped::set(&index::CHECK_CHANGED, true);
    let (mut read, mut back) = (0, 0);
    for seed in 0..8u64 {
        let mut g = Gen(seed.wrapping_add(0x51ab));
        let head = "ObjectPropertyRange(:p2 :C7)\nHasKey(:C3 (:p0) ())\nHasKey(:C5 () (:d))\nDataPropertyAssertion(:d :i4 \"1\"^^xsd:integer)\nSubClassOf(:C6 ObjectSomeValuesFrom(:p0 ObjectOneOf(:i5)))";
        let mut held: Vec<String> = (0..8).map(|_| g.axiom()).collect();
        held.extend((0..10).map(|_| g.assertion()));
        let body = |held: &[String]| {
            let mut v: Vec<&String> = held.iter().collect();
            v.sort();
            v.dedup();
            let v: Vec<&str> = v.into_iter().map(String::as_str).collect();
            format!("{head}\n{}", v.join("\n"))
        };
        let base = body(&held);
        let mut steps = Vec::new();
        for _ in 0..8 {
            for _ in 0..=g.next(3) {
                if !held.is_empty() && g.next(2) == 0 {
                    let i = g.next(held.len() as u64) as usize;
                    held.remove(i);
                } else if g.next(3) == 0 {
                    held.push(g.axiom());
                } else {
                    held.push(g.assertion());
                }
            }
            steps.push(body(&held));
        }
        steps.dedup();
        for threads in [1, 4] {
            let mut sat = Saturation::new();
            let mut last = distinct(&base);
            let refs: Vec<&AxiomKind> = last.iter().collect();
            sat.classify(&refs, None, &lim(threads)).unwrap();
            for step in &steps {
                let now = distinct(step);
                let (before, handed) = (patched_invalidations(), handbacks());
                edit(&mut sat, &last, &now, threads);
                back += handbacks() - handed;
                if patched_invalidations() > before {
                    read += 1;
                    let (after, ix_after) = (patches(), index_patches());
                    oracle(&mut sat, &now);
                    retained_norm::PATCHES.with(|c| c.set(after));
                    retained_norm::INDEX_PATCHES.with(|c| c.set(ix_after));
                }
                last = now;
            }
        }
    }
    assert!(
        read > 24,
        "the edits read their changes from the patch ({read})"
    );
    assert_eq!(back, 0, "no edit hands the index back");
}

impl Gen {
    /// An axiom with self restrictions over the roles `:p0`, `:p1`, the ranged role
    /// `:p2`, the reflexive role `:p3` and the chain's role `:p4`.
    fn self_axiom(&mut self) -> String {
        let (r, a, b) = (self.next(5), self.next(8), self.next(8));
        match self.next(6) {
            0 | 1 => format!("SubClassOf(ObjectHasSelf(:p{r}) :C{a})"),
            2 | 3 => format!("SubClassOf(:C{a} ObjectHasSelf(:p{r}))"),
            4 => format!(
                "SubClassOf(ObjectSomeValuesFrom(:p{} ObjectHasSelf(:p{r})) :C{b})",
                self.next(2)
            ),
            _ => format!("ClassAssertion(ObjectHasSelf(:p{r}) :i{b})"),
        }
    }
}

/// Randomized batches of self restrictions, assertions and class axioms, which start
/// and end without individuals or self restrictions now and then, each compared with a
/// fresh run and its instances, a counted build of the index and a comparison of the
/// index before and after its patch (roadmap items 1259 and 1365).
#[test]
fn randomized_self_restriction_and_removal_batches_match_a_fresh_run() {
    let _check = retained_norm::Scoped::set(&index::CHECK_CHANGED, true);
    let (mut read, back) = (0, handbacks());
    for seed in 0..12u64 {
        let mut g = Gen(seed.wrapping_add(0x1259));
        let head = "ObjectPropertyRange(:p2 :C7)\nSubObjectPropertyOf(:p0 :p1)\nReflexiveObjectProperty(:p3)\n\
            SubObjectPropertyOf(ObjectPropertyChain(:p1 :p1) :p4)\nDeclaration(Class(:C0))";
        let mut held: Vec<String> = (0..10).map(|_| g.axiom()).collect();
        let body = |held: &[String]| {
            let mut v: Vec<&String> = held.iter().collect();
            v.sort();
            v.dedup();
            let v: Vec<&str> = v.into_iter().map(String::as_str).collect();
            format!("{head}\n{}", v.join("\n"))
        };
        let base = body(&held);
        let mut steps = Vec::new();
        for _ in 0..10 {
            match g.next(8) {
                // a batch removes the individuals, the self restrictions or a half
                0 => held.retain(|l| !l.contains(":i")),
                1 => held.retain(|l| !l.contains("HasSelf")),
                2 => held.retain(|_| g.next(2) == 0),
                _ => {}
            }
            for _ in 0..=g.next(5) {
                match g.next(5) {
                    0 if !held.is_empty() => {
                        let i = g.next(held.len() as u64) as usize;
                        held.remove(i);
                    }
                    1 => held.push(g.axiom()),
                    2 => held.push(g.assertion()),
                    _ => held.push(g.self_axiom()),
                }
            }
            steps.push(body(&held));
        }
        steps.dedup();
        for threads in [1, 4] {
            let mut sat = Saturation::new();
            let mut last = distinct(&base);
            let refs: Vec<&AxiomKind> = last.iter().collect();
            sat.classify(&refs, None, &lim(threads)).unwrap();
            for step in &steps {
                let now = distinct(step);
                let before = patched_invalidations();
                edit(&mut sat, &last, &now, threads);
                if patched_invalidations() > before {
                    read += 1;
                    let (after, ix_after) = (patches(), index_patches());
                    oracle(&mut sat, &now);
                    retained_norm::PATCHES.with(|c| c.set(after));
                    retained_norm::INDEX_PATCHES.with(|c| c.set(ix_after));
                }
                last = now;
            }
        }
    }
    assert!(
        read > 60,
        "the edits read their changes from the patch ({read})"
    );
    assert_eq!(handbacks(), back, "no edit hands the index back");
}

/// Individual counts that do not follow the held axioms keep the state: class edits
/// still patch it and the index, while an edit that names an individual normalizes every
/// axiom, and the runs answer as fresh ones (roadmap item 1365).
#[test]
fn inexact_individual_counts_patch_class_edits_and_not_individual_ones() {
    let _inexact = retained_norm::Scoped::set(&retained_norm::INEXACT, true);
    let (mut sat, warm) = kept(ABOX);
    assert!(
        !sat.retained_norm.as_ref().unwrap().individual_counts().1,
        "the counts are not exact"
    );
    let class = kinds(&abox_with(&["SubClassOf(:H :A)", "SubClassOf(:I :H)"]));
    let (p, ix) = (patches(), index_patches());
    edit(&mut sat, &warm, &class, 1);
    assert_eq!(patches(), p + 1, "a class edit patches the state");
    assert_eq!(index_patches(), ix + 1, "and the index");
    let named = kinds(&abox_with(&[
        "SubClassOf(:H :A)",
        "SubClassOf(:I :H)",
        "ClassAssertion(:B :g)",
    ]));
    let (p, ix) = (patches(), index_patches());
    edit(&mut sat, &class, &named, 1);
    assert_eq!(
        patches(),
        p,
        "an edit that names an individual does not patch"
    );
    assert_eq!(index_patches(), ix);
    let back = kinds(&abox_with(&["SubClassOf(:H :A)", "ClassAssertion(:B :g)"]));
    let p = patches();
    edit(&mut sat, &named, &back, 1);
    assert_eq!(patches(), p + 1, "the class edit after it patches");
}

/// What [`RetainedNorm::apply`] allocates for an edit of hundreds of assertions over
/// new individuals stays within [`RetainedNorm::apply_bound`] (roadmap item 1365).
#[test]
fn the_apply_bound_covers_a_wide_assertion_edit() {
    let (mut sat, _) = kept(ABOX);
    let mut r = sat.retained_norm.take().unwrap();
    let lines: Vec<String> = (0..300)
        .flat_map(|i| {
            [
                format!("ClassAssertion(:B :w{i})"),
                format!("ObjectPropertyAssertion(:p :w{i} :v{i})"),
                format!("SameIndividual(:w{i} :u{i})"),
            ]
        })
        .collect();
    let add = kinds(&lines.join("\n"));
    let added: Vec<&AxiomKind> = add.iter().collect();
    let gone = Normalized::default();
    let mut new = Normalized::default();
    normalize_axioms(
        &added,
        0,
        &vec![false; added.len()],
        &mut sat.interner,
        &mut new,
        &lim(1),
        None,
    )
    .unwrap();
    assert!(
        new.ax.individuals.len() >= 300,
        "the edit asserts individuals"
    );
    let bound = r.apply_bound(
        &gone.ax,
        &new.ax,
        sat.interner.classes.len(),
        sat.interner.individuals.len(),
    );
    let (ok, sample) =
        numeric::tests::measure(|| r.apply(&gone.ax, &[], &new.ax, &added, &sat.interner, &lim(1)));
    assert_eq!(
        ok.unwrap(),
        Some(true),
        "the edit applies and names individuals"
    );
    assert!(sample.peak > 0);
    assert!(
        sample.peak <= bound,
        "the bound {bound} covers the {} bytes that the patch allocated",
        sample.peak
    );
}

/// An edit of assertions over new individuals admits the growth of the kept state
/// through a kept run.
#[test]
fn a_wide_assertion_edit_admits_the_growth_of_the_state() {
    let (mut sat, warm) = kept(ABOX);
    let lines: Vec<String> = (0..60)
        .map(|i| format!("ClassAssertion(:B :w{i})"))
        .collect();
    let mut refs: Vec<&str> = vec!["SubClassOf(:H :A)"];
    refs.extend(lines.iter().map(String::as_str));
    let now = kinds(&abox_with(&refs));
    let before = patches();
    let _growth = retained_norm::Scoped::set(&retained_norm::GROWTH, (0, 0));
    edit(&mut sat, &warm, &now, 1);
    assert_eq!(patches(), before + 1, "the wide edit patches");
    let (bound, grown) = retained_norm::GROWTH.with(|g| g.get());
    assert!(grown > 0, "the state grows");
    assert!(
        bound >= grown,
        "the admitted bound {bound} covers the growth {grown}"
    );
}

/// [`ABOX`] with enough named individuals that the index patch's read of the met
/// individuals polls and allocates, and `lines`.
fn abox_many(lines: &[&str]) -> String {
    let many: Vec<String> = (0..40)
        .map(|i| format!("ClassAssertion(:B :m{i})"))
        .collect();
    let mut refs: Vec<&str> = many.iter().map(String::as_str).collect();
    refs.extend_from_slice(lines);
    abox_with(&refs)
}

/// A cancellation at a poll inside the index patch's read of the met individuals stops
/// the run, which keeps no index and no changes, and the edits after it match a fresh
/// run and read their changes from the patch again.
#[test]
fn a_stop_inside_the_read_of_the_individuals_starts_again() {
    let (mut sat, warm) = kept(&abox_many(&[]));
    let now = kinds(&abox_many(&["SubClassOf(:H :A)", "ClassAssertion(:B :g)"]));
    let _polls = retained_norm::Scoped::set(&index::REREAD_POLLS, 0);
    let ix = index_patches();
    let limits = Limits {
        cancelled: Some(std::sync::Arc::new(|| {
            index::REREAD_POLLS.with(|c| c.get()) >= 1
        })),
        ..lim(1)
    };
    let out = edit_with(&mut sat, &warm, &now, &limits);
    assert!(matches!(out, Err(Error::Cancelled)), "{:?}", out.err());
    assert!(
        index::REREAD_POLLS.with(|c| c.get()) >= 1,
        "the stop came at a poll inside the read of the individuals"
    );
    assert_eq!(index_patches(), ix, "a stopped patch is not a patch");
    assert!(sat.patch_ix.is_none() && sat.index.is_none());
    assert!(sat.patch_changed.is_none() && sat.patch_back.is_none());
    edit(&mut sat, &warm, &now, 1);
    let next = kinds(&abox_many(&[
        "SubClassOf(:H :A)",
        "ClassAssertion(:B :g)",
        "ClassAssertion(:C :g)",
    ]));
    let read = patched_invalidations();
    edit(&mut sat, &now, &next, 1);
    edit(&mut sat, &next, &now, 1);
    assert!(
        patched_invalidations() > read,
        "the edits after it read their changes from the patch"
    );
}

/// A memory budget that refuses an admission inside the index patch's read of the met
/// individuals stops the patch, and the kept run starts again with the answer of a fresh
/// run.
#[test]
fn a_refusal_inside_the_read_of_the_individuals_starts_again() {
    let (mut sat, warm) = kept(&abox_many(&[]));
    let now = kinds(&abox_many(&["SubClassOf(:H :A)", "ClassAssertion(:B :g)"]));
    let ix = index_patches();
    let _refuse = retained_norm::Scoped::set(&index::REREAD_REFUSE, true);
    edit(&mut sat, &warm, &now, 1);
    assert!(
        !index::REREAD_REFUSE.with(|c| c.get()),
        "the read of the individuals reached an admission"
    );
    assert_eq!(index_patches(), ix, "the refused patch is not a patch");
    let next = kinds(&abox_many(&[
        "SubClassOf(:H :A)",
        "ClassAssertion(:B :g)",
        "ClassAssertion(:C :g)",
    ]));
    let read = patched_invalidations();
    edit(&mut sat, &now, &next, 1);
    edit(&mut sat, &next, &now, 1);
    assert!(
        patched_invalidations() > read,
        "the edits after it read their changes from the patch"
    );
}

/// A base with lone class assertions of anonymous individuals that stand for one
/// another, which a run leaves out of the list it reads (roadmap item 1281), beside
/// named individuals.
const REIFIED: &str = "SubClassOf(:A :B)\n\
    ClassAssertion(:A _:x1)\n\
    ClassAssertion(:A _:x2)\n\
    ClassAssertion(:A _:x3)\n\
    ClassAssertion(:C _:y1)\n\
    ClassAssertion(:C _:y2)\n\
    ClassAssertion(:B :a)\n\
    ObjectPropertyAssertion(:p :a :b)";

fn reified_with(lines: &[&str]) -> String {
    let mut s = REIFIED.to_string();
    for l in lines {
        s.push('\n');
        s.push_str(l);
    }
    s
}

/// Over a list that leaves out interchangeable class assertions, edits of class axioms
/// and of assertions about named individuals patch the kept state and the index, while
/// edits of the anonymous assertions, which can change what the list leaves out,
/// normalize every axiom, and the runs answer as fresh ones, at one and four threads
/// (roadmap item 1365).
#[test]
fn edits_beside_interchangeable_assertions_patch() {
    let base = kinds(REIFIED);
    let refs: Vec<&AxiomKind> = base.iter().collect();
    let (list, _) = interchangeable(&refs, 0, &lim(1)).unwrap();
    assert_eq!(
        list.map(|l| base.len() - l.len()),
        Some(3),
        "the run leaves three assertions out"
    );
    let patched = [
        reified_with(&["SubClassOf(:H :A)"]),
        reified_with(&["SubClassOf(:H :A)", "ClassAssertion(:H :g)"]),
        reified_with(&["ClassAssertion(:H :g)", "ObjectPropertyAssertion(:p :g :a)"]),
        reified_with(&["ObjectPropertyAssertion(:p :g :a)", "SubClassOf(:C :B)"]),
    ];
    let steps: Vec<&str> = patched.iter().map(String::as_str).collect();
    for threads in [1, 4] {
        let start = patched_invalidations();
        let (norm, ix) = index_sequence(REIFIED, &steps, threads);
        assert_eq!(norm, steps.len() - 1, "{threads}: the edits patch");
        assert_eq!(ix, norm, "{threads}: every patched state patches the index");
        assert!(
            patched_invalidations() - start >= ix,
            "{threads}: the patched runs read their changes from the patch"
        );
    }
    // edits of the anonymous assertions: the one that stands for the others goes while
    // others stay, one that is left out goes, one with a lesser label comes, and one
    // that another axiom names, which no longer stands for the others
    let (mut sat, warm) = kept(REIFIED);
    let anonymous = [
        reified_with(&["SubClassOf(:H :A)"]).replace("ClassAssertion(:A _:x1)\n", ""),
        reified_with(&["SubClassOf(:H :A)"])
            .replace("ClassAssertion(:A _:x1)\n", "")
            .replace("ClassAssertion(:A _:x3)\n", ""),
        reified_with(&["SubClassOf(:H :A)", "ClassAssertion(:A _:x0)"]),
        reified_with(&["SubClassOf(:H :A)", "ObjectPropertyAssertion(:p :a _:y1)"]),
    ];
    let mut held = warm;
    for (i, step) in anonymous.iter().enumerate() {
        let now = kinds(step);
        let p = patches();
        edit(&mut sat, &held, &now, 1);
        assert_eq!(patches(), p, "anonymous step {i} normalizes every axiom");
        // a class edit after it patches again
        let mut text = step.clone();
        text.push_str("\nSubClassOf(:I :H)");
        let then = kinds(&text);
        edit(&mut sat, &now, &then, 1);
        let p = patches();
        edit(&mut sat, &then, &now, 1);
        assert_eq!(
            patches(),
            p + 1,
            "the class edits after anonymous step {i} patch"
        );
        oracle(&mut sat, &now);
        held = now;
    }
}

/// A state kept over every axiom does not patch a run over a list that leaves
/// interchangeable assertions out, nor the reverse, and the runs answer as fresh ones.
#[test]
fn a_state_kept_over_another_list_is_not_patched() {
    let (mut sat, warm) = kept(REIFIED);
    assert!(sat.retained_norm.as_ref().unwrap().filtered);
    let now = kinds(&reified_with(&["SubClassOf(:H :A)", "SubClassOf(:I :H)"]));
    let p = patches();
    {
        let _all = retained_norm::Scoped::set(&retained_norm::NO_INTERCHANGE, true);
        edit(&mut sat, &warm, &now, 1);
    }
    assert_eq!(
        patches(),
        p,
        "a run over every axiom does not patch a filtered state"
    );
    assert!(sat.retained_norm.as_ref().is_some_and(|r| !r.filtered));
    let then = kinds(&reified_with(&["SubClassOf(:H :A)"]));
    edit(&mut sat, &now, &then, 1);
    assert_eq!(
        patches(),
        p,
        "a filtered run does not patch a state over every axiom"
    );
    assert!(sat.retained_norm.as_ref().is_some_and(|r| r.filtered));
    edit(&mut sat, &then, &now, 1);
    assert_eq!(patches(), p + 1, "the next run over the same list patches");
    oracle(&mut sat, &now);
}

#[test]
fn first_counted_build_preadmits_counts_under_real_cap_and_pool() {
    // Part 1: First counted build (no prior retained_norm or counts). Use many LHS-only
    // existential expressions and empty-role existentials so `Counts` is substantial,
    // and verify that both a real `max_memory` cap and a real `charge` pool refuse the
    // optional `Counts` pre-admission before allocating it while the run stays usable.
    let mut body = String::from(
        "SubObjectPropertyOf(:bot owl:bottomObjectProperty)\n\
         ReflexiveObjectProperty(:ref)\n\
         ObjectPropertyRange(:ref :R)\n\
         SubClassOf(:C0 :C1)\n",
    );
    for i in 0..20 {
        body.push_str(&format!("Declaration(Class(:C{i}))\n"));
        body.push_str(&format!("Declaration(ObjectProperty(:p{i}))\n"));
    }
    for i in 0..20 {
        for j in 0..20 {
            for k in 0..8 {
                body.push_str(&format!(
                    "SubClassOf(ObjectSomeValuesFrom(:p{i} ObjectSomeValuesFrom(:p{j} ObjectSomeValuesFrom(:p{k} :C0))) :C1)\n"
                ));
            }
        }
    }
    for i in 0..10 {
        for j in 0..10 {
            body.push_str(&format!(
                "SubClassOf(:C2 ObjectSomeValuesFrom(:bot ObjectSomeValuesFrom(:p{i} ObjectSomeValuesFrom(:p{j} :C3))))\n"
            ));
        }
    }
    // The index build admits its buffers as it fills them, and it releases the buffer of
    // told pairs, 8 bytes a pair and up to twice that at its grown capacity, before it
    // asks for the counts, 8 bytes an expression. A cap can therefore refuse the counts
    // and nothing before them only where the counts take more than the buffers released
    // by then. Each of these axioms adds one told pair and a path of 16 restrictions over
    // a class of its own, so the expressions outnumber the told pairs by about three to
    // one.
    for i in 0..400 {
        let mut lhs = format!(":Deep{i}");
        for d in 0..16 {
            lhs = format!("ObjectSomeValuesFrom(:p{} {lhs})", d % 20);
        }
        body.push_str(&format!("SubClassOf({lhs} :C1)\n"));
    }
    let base = kinds(&body);
    let mut next_body = body.clone();
    next_body.push_str("SubClassOf(:Probe :C0)\n");
    let now = kinds(&next_body);
    let mut third_body = next_body.clone();
    third_body.push_str("SubClassOf(:Probe2 :Probe)\n");
    let third = kinds(&third_body);
    let base_refs: Vec<&AxiomKind> = base.iter().collect();
    let now_refs: Vec<&AxiomKind> = now.iter().collect();
    let third_refs: Vec<&AxiomKind> = third.iter().collect();
    let fresh = Saturation::new()
        .classify(&now_refs, None, &lim(1))
        .unwrap();
    let fresh3 = Saturation::new()
        .classify(&third_refs, None, &lim(1))
        .unwrap();

    // Measure first kept edit peak WITH counts.
    let mut sat_with = Saturation::new();
    sat_with.classify(&base_refs, None, &lim(1)).unwrap();
    let out_with = edit_with(&mut sat_with, &base, &now, &lim(1)).unwrap();
    assert!(out_with.stats.incremental);
    assert!(
        sat_with
            .index
            .as_ref()
            .is_some_and(|ix| ix.counts.is_some()),
        "uncapped first kept edit builds counts"
    );
    let counts_sz = sat_with
        .index
        .as_ref()
        .unwrap()
        .counts
        .as_ref()
        .unwrap()
        .bytes();
    assert!(counts_sz > 16_000, "counts are substantial: {counts_sz}");
    let peak_with = out_with.stats.peak_memory;

    let pool = |cap: usize| {
        let paid = std::sync::Arc::new(AtomicUsize::new(0));
        Limits {
            charge: Some(std::sync::Arc::new(move |n: usize| {
                let was = paid.load(Ordering::SeqCst);
                was + n <= cap && {
                    paid.fetch_add(n, Ordering::SeqCst);
                    true
                }
            })),
            ..lim(1)
        }
    };
    let step = (counts_sz / 4).max(1024);
    for (name, make) in [
        (
            "cap",
            &(|cap: usize| Limits {
                max_memory: Some(cap),
                ..lim(1)
            }) as &dyn Fn(usize) -> Limits,
        ),
        ("pool", &pool),
    ] {
        let mut refused_first = 0;
        for i in 1..48 {
            let cap = peak_with.saturating_sub(i * step);
            let mut sat = Saturation::new();
            sat.classify(&base_refs, None, &lim(1)).unwrap();
            let _ref = retained_norm::Scoped::set(&index::COUNTS_BUILD_REFUSALS, 0);
            let res = edit_with(&mut sat, &base, &now, &make(cap));
            let refused = index::COUNTS_BUILD_REFUSALS.with(|c| c.get());
            match res {
                Ok(out) => {
                    assert_eq!(out.taxonomy, fresh.taxonomy, "{name} {cap}");
                    if refused > 0 {
                        assert!(
                            sat.index.as_ref().is_some_and(|ix| ix.counts.is_none()),
                            "{name} {cap}: refused counts build leaves counts absent"
                        );
                        refused_first += 1;
                        let out3 = edit_with(&mut sat, &now, &third, &lim(1)).unwrap();
                        assert_eq!(out3.taxonomy, fresh3.taxonomy, "{name} {cap} follow-up");
                    }
                }
                Err(Error::Memory { .. }) => {
                    if refused > 0 {
                        refused_first += 1;
                    }
                }
                Err(e) => panic!("{name} {cap}: {e:?}"),
            }
        }
        assert!(
            refused_first > 0,
            "{name}: first counted build must hit counts pre-admission refusal at the boundary"
        );
    }

    // Part 2: Read-only handback (`patch_back` live in the build budget floor during
    // `Index::build_counted`, dropped before saturation). Because `patch_back` pushes
    // `Index::build_counted` to the global peak, a cap right at the `Counts` boundary
    // refuses `Counts` while the kept run STILL completes incrementally without counts.
    let mut hb_body = body.clone();
    hb_body.push_str(
        "ObjectPropertyRange(:ranged :C1)\n\
         ClassAssertion(:C0 :indA)\n\
         ClassAssertion(:C1 :indB)\n",
    );
    let (mut sat_hb_ref, warm_hb) = kept(&hb_body);
    let mut hb_next_body = hb_body.clone();
    hb_next_body.push_str("SubClassOf(:H :A)\nObjectPropertyAssertion(:fresh :indA :indB)\n");
    let hb_now = kinds(&hb_next_body);
    let hb_now_refs: Vec<&AxiomKind> = hb_now.iter().collect();
    let fresh_hb = Saturation::new()
        .classify(&hb_now_refs, None, &lim(1))
        .unwrap();
    let hb_start = handbacks();
    let out_hb_with = edit_with(&mut sat_hb_ref, &warm_hb, &hb_now, &lim(1)).unwrap();
    assert!(out_hb_with.stats.incremental);
    assert_eq!(
        handbacks(),
        hb_start + 1,
        "an assertion over a new role hands back the old index"
    );
    let hb_peak = out_hb_with.stats.peak_memory;
    let hb_counts_sz = sat_hb_ref
        .index
        .as_ref()
        .unwrap()
        .counts
        .as_ref()
        .unwrap()
        .bytes();
    let hb_step = (hb_counts_sz / 8).max(512);
    for (name, make) in [
        (
            "cap",
            &(|cap: usize| Limits {
                max_memory: Some(cap),
                ..lim(1)
            }) as &dyn Fn(usize) -> Limits,
        ),
        ("pool", &pool),
    ] {
        let mut skipped_counts_kept = 0;
        for i in 1..24 {
            let cap = hb_peak.saturating_sub(i * hb_step);
            let (mut sat, warm) = kept(&hb_body);
            let _ref = retained_norm::Scoped::set(&index::COUNTS_BUILD_REFUSALS, 0);
            let res = edit_with(&mut sat, &warm, &hb_now, &make(cap));
            let refused = index::COUNTS_BUILD_REFUSALS.with(|c| c.get());
            match res {
                Ok(out) => {
                    assert_eq!(out.taxonomy, fresh_hb.taxonomy, "handback {name} {cap}");
                    if refused > 0
                        && out.stats.incremental
                        && sat.index.as_ref().is_some_and(|ix| ix.counts.is_none())
                    {
                        assert!(
                            out.stats.peak_memory <= cap,
                            "handback {name} cap={cap} peak={}",
                            out.stats.peak_memory
                        );
                        skipped_counts_kept += 1;
                    }
                }
                Err(Error::Memory { .. }) => {}
                Err(e) => panic!("handback {name} {cap}: {e:?}"),
            }
        }
        assert!(
            skipped_counts_kept > 0,
            "handback {name}: a cap at the counts boundary must refuse counts and still complete incrementally without them"
        );
    }
}

#[test]
fn extra_told_tombstones_preserve_resident_bytes_and_preadmit_grow() {
    // Construct a 32-bucket `Counts.extra` (`len == 28`, `phys_cap == 28`) where
    // removing 14 empty-role existential axioms leaves 14 hashbrown tombstones
    // (`len == 14`, `capacity == 14`, `phys_cap == 28`).
    let mut found: Option<(Vec<String>, Vec<usize>)> = None;
    for seed in 0usize..256 {
        let mut lines: Vec<String> = vec![
            "SubObjectPropertyOf(:bot owl:bottomObjectProperty)".to_string(),
            "SubClassOf(:KeepA :KeepB)".to_string(),
        ];
        // Padding classes shift expression IDs so hashbrown slot grouping hits a full
        // 16-slot SIMD group where removals leave tombstones.
        for p in 0..seed {
            lines.push(format!("Declaration(Class(:Pad{p}))"));
        }
        let first_e = lines.len();
        for i in 0..28 {
            lines.push(format!(
                "SubClassOf(:E{i} ObjectSomeValuesFrom(:bot :F{i}))"
            ));
        }
        let body = lines.join("\n");
        let (sat, _) = kept(&body);
        let extra = &sat.index.as_ref().unwrap().counts.as_ref().unwrap().extra;
        if extra.len() != 28 || extra.capacity() != 28 || extra.phys_cap() != 28 {
            continue;
        }
        // Probe directly on a same-layout `FxHashMap` populated in identical insertion
        // order (not `extra.clone()`, which rehashes into a different probe order).
        let bot_role = sat
            .interner
            .role_id(&index::RoleName::Object(ObjectProperty::new(
                "urn:norm:bot",
            )))
            .expect("bot role");
        let mut keys: Vec<(usize, (index::Ex, index::Ex))> = Vec::with_capacity(28);
        for i in 0..28 {
            let f_cls = Class::new(format!("urn:norm:F{i}"));
            let f_id = sat
                .interner
                .classes
                .iter()
                .position(|c| *c == f_cls)
                .expect("filler class") as u32;
            let f_ex = sat
                .interner
                .get(&index::Node::Class(f_id))
                .expect("filler ex");
            let exist_ex = sat
                .interner
                .get(&index::Node::Exist(bot_role, f_ex))
                .expect("exist ex");
            keys.push((first_e + i, (exist_ex, index::BOTTOM)));
        }
        let mut sim: FxHashMap<(index::Ex, index::Ex), u32> =
            FxHashMap::with_capacity_and_hasher(28, Default::default());
        for &(_, k) in &keys {
            sim.insert(k, 1);
        }
        if sim.capacity() != 28 {
            continue;
        }
        let mut rm: Vec<usize> = Vec::new();
        for &(line_idx, k) in &keys {
            if rm.len() == 14 {
                break;
            }
            let before_cap = sim.capacity();
            let v = sim.remove(&k).unwrap();
            if sim.capacity() < before_cap {
                rm.push(line_idx);
            } else {
                sim.insert(k, v);
            }
        }
        if sim.len() == 14 && sim.capacity() == 14 {
            found = Some((lines, rm));
            break;
        }
    }
    let (base_lines, rm_line_indices) = found
        .expect("must find a 32-bucket Counts.extra layout with 14 tombstone-leaving removals");

    let make_tombstoned = || {
        let body = base_lines.join("\n");
        let (mut sat, warm) = kept(&body);
        let counts_bytes_full = sat.index.as_ref().unwrap().counts.as_ref().unwrap().bytes();
        let after_lines: Vec<String> = base_lines
            .iter()
            .enumerate()
            .filter(|(idx, _)| !rm_line_indices.contains(idx))
            .map(|(_, s)| s.clone())
            .collect();
        let mut after_body = after_lines.join("\n");
        after_body.push_str("\nSubClassOf(:H :A)");
        let after_rm = kinds(&after_body);
        let p_start = index_patches();
        edit(&mut sat, &warm, &after_rm, 1);
        assert_eq!(index_patches(), p_start + 1, "removal patches in place");
        (sat, after_body, after_rm, counts_bytes_full)
    };

    let (mut sat, after_body, after_rm, counts_bytes_full) = make_tombstoned();
    let counts_after = sat.index.as_ref().unwrap().counts.as_ref().unwrap();
    assert_eq!(counts_after.extra.len(), 14);
    assert_eq!(counts_after.extra.capacity(), 14);
    assert_eq!(counts_after.extra.phys_cap(), 28);
    assert_eq!(
        counts_after.bytes(),
        counts_bytes_full,
        "tombstones must not shrink reported resident Counts::bytes()"
    );
    let counts_cloned = counts_after.clone();
    assert_eq!(counts_cloned.extra.len(), 14);
    assert_eq!(counts_cloned.extra.capacity(), 14);
    assert_eq!(counts_cloned.extra.phys_cap(), 28);
    assert_eq!(
        counts_cloned.bytes(),
        counts_bytes_full,
        "cloning a tombstoned PhysHashMap must preserve its physical-capacity byte estimate"
    );
    assert_eq!(
        counts_cloned.extra.grow_bound(1),
        counts_after.extra.grow_bound(1),
        "cloning a tombstoned PhysHashMap must preserve its reallocation growth bound"
    );

    // Inserting 1 new empty-role existential must grow 32 -> 64 buckets (`capacity == 56`)
    // and pre-admit the full 64-bucket table size, not 32 buckets.
    let mut grow_body = after_body.clone();
    grow_body.push_str("\nSubClassOf(:ENew ObjectSomeValuesFrom(:bot :FNew))");
    let after_grow = kinds(&grow_body);
    let grow_refs: Vec<&AxiomKind> = after_grow.iter().collect();
    let fresh_grow = Saturation::new()
        .classify(&grow_refs, None, &lim(1))
        .unwrap();

    let table_64 =
        dl_clause::hash_table_bytes(56, std::mem::size_of::<((index::Ex, index::Ex), u32)>());
    let _admitted = retained_norm::Scoped::set(&index::PATCH_ADMITTED, 0);
    let p_start = index_patches();
    let out_grow = edit_with(&mut sat, &after_rm, &after_grow, &lim(1)).unwrap();
    assert_eq!(index_patches(), p_start + 1, "grow patches in place");
    assert_eq!(out_grow.taxonomy, fresh_grow.taxonomy);
    let admitted = index::PATCH_ADMITTED.with(|c| c.get());
    assert!(
        admitted >= table_64,
        "tombstone-bearing Counts.extra grow must admit the 64-bucket table ({table_64}), got {admitted}"
    );
    let extra_grown = &sat.index.as_ref().unwrap().counts.as_ref().unwrap().extra;
    assert_eq!(extra_grown.len(), 15);
    assert_eq!(extra_grown.capacity(), 56);
    assert_eq!(extra_grown.phys_cap(), 56);

    // Real cap and real pool refusal on the tombstone-triggered 64-bucket growth.
    let peak = out_grow.stats.peak_memory;
    let pool = |cap: usize| {
        let paid = std::sync::Arc::new(AtomicUsize::new(0));
        Limits {
            charge: Some(std::sync::Arc::new(move |n: usize| {
                let was = paid.load(Ordering::SeqCst);
                was + n <= cap && {
                    paid.fetch_add(n, Ordering::SeqCst);
                    true
                }
            })),
            ..lim(1)
        }
    };
    let step = (table_64 / 8).max(32);
    for (name, make) in [
        (
            "cap",
            &(|cap: usize| Limits {
                max_memory: Some(cap),
                ..lim(1)
            }) as &dyn Fn(usize) -> Limits,
        ),
        ("pool", &pool),
    ] {
        let mut refused_in_patch = 0;
        for i in 1..48 {
            let cap = peak.saturating_sub(i * step);
            let (mut sat_c, _, rm_c, _) = make_tombstoned();
            let _ref = retained_norm::Scoped::set(&index::PATCH_BUDGET_REFUSALS, 0);
            let res = edit_with(&mut sat_c, &rm_c, &after_grow, &make(cap));
            let refused = index::PATCH_BUDGET_REFUSALS.with(|c| c.get());
            match res {
                Ok(out) => {
                    assert_eq!(out.taxonomy, fresh_grow.taxonomy, "{name} {cap}");
                    if refused > 0 {
                        assert!(
                            !out.stats.incremental,
                            "{name} {cap}: refused patch restarts"
                        );
                        refused_in_patch += 1;
                    }
                }
                Err(Error::Memory { .. }) => {
                    if refused > 0 {
                        refused_in_patch += 1;
                    }
                }
                Err(e) => panic!("{name} {cap}: {e:?}"),
            }
        }
        assert!(
            refused_in_patch > 0,
            "{name}: a real cap must refuse the tombstone-bearing Counts.extra 64-bucket growth inside the patch"
        );
    }
}

#[test]
fn wide_head_and_disjoint_set_poll_mid_pass_and_preflight_propagates_stop() {
    // Part A: one head `:A` with 200 told subsumers, edited by REMOVING 1 subsumer
    // (in-place shrink, zero `relayout`, touching only that single head).
    let mut head_lines: Vec<String> = Vec::with_capacity(200);
    for i in 0..200 {
        head_lines.push(format!("SubClassOf(:A :B{i})"));
    }
    let head_body = head_lines.join("\n");
    let (mut sat, warm) = kept(&head_body);
    let mut next_body = head_lines[..199].join("\n");
    next_body.push_str("\nSubClassOf(:H :A)");
    let now = kinds(&next_body);
    let _polls = retained_norm::Scoped::set(&index::PATCH_POLLS, 0);
    let p_start = index_patches();
    edit_with(&mut sat, &warm, &now, &lim(1)).unwrap();
    assert_eq!(index_patches(), p_start + 1);
    let total_head_polls = index::PATCH_POLLS.with(|c| c.get());
    assert!(
        total_head_polls >= 24,
        "wide single head (200 entries, in-place) must poll across multiple intervals, got {total_head_polls}"
    );
    // Cancel after work on that single head has already begun (`PATCH_POLLS >= 3`).
    let (mut sat_c, warm_c) = kept(&head_body);
    let _polls_c = retained_norm::Scoped::set(&index::PATCH_POLLS, 0);
    let p_c = index_patches();
    let cancel_head = Limits {
        cancelled: Some(std::sync::Arc::new(|| {
            index::PATCH_POLLS.with(|c| c.get()) >= 3
        })),
        ..lim(1)
    };
    let err = edit_with(&mut sat_c, &warm_c, &now, &cancel_head).unwrap_err();
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    let stopped_at = index::PATCH_POLLS.with(|c| c.get());
    assert!(
        stopped_at >= 3 && stopped_at < total_head_polls,
        "must stop mid-head: stopped_at={stopped_at}, total={total_head_polls}"
    );
    assert_eq!(index_patches(), p_c, "cancelled patch does not count");

    // Part B: one disjointness set with 300 members, regrouped by a small disjoint edit.
    let mut disj_body = String::from("DisjointClasses(");
    for i in 0..300 {
        if i > 0 {
            disj_body.push(' ');
        }
        disj_body.push_str(&format!(":D{i}"));
    }
    disj_body.push_str(")\nSubClassOf(:A :B)\n");
    let (mut sat_d, warm_d) = kept(&disj_body);
    let mut next_d = disj_body.clone();
    next_d.push_str("DisjointClasses(:X :Y)\nSubClassOf(:H :A)\n");
    let now_d = kinds(&next_d);
    let _polls_d = retained_norm::Scoped::set(&index::PATCH_POLLS, 0);
    let p_start_d = index_patches();
    edit_with(&mut sat_d, &warm_d, &now_d, &lim(1)).unwrap();
    assert_eq!(index_patches(), p_start_d + 1);
    let total_disj_polls = index::PATCH_POLLS.with(|c| c.get());
    assert!(
        total_disj_polls >= 48,
        "wide single disjointness set (300 members) must poll across multiple intervals in regroup, got {total_disj_polls}"
    );
    let (mut sat_dc, warm_dc) = kept(&disj_body);
    let _polls_dc = retained_norm::Scoped::set(&index::PATCH_POLLS, 0);
    let cancel_disj = Limits {
        cancelled: Some(std::sync::Arc::new(|| {
            index::PATCH_POLLS.with(|c| c.get()) >= 10
        })),
        ..lim(1)
    };
    let err_d = edit_with(&mut sat_dc, &warm_dc, &now_d, &cancel_disj).unwrap_err();
    assert!(matches!(err_d, Error::Cancelled), "got {err_d:?}");
    let stopped_d = index::PATCH_POLLS.with(|c| c.get());
    assert!(
        stopped_d >= 10 && stopped_d < total_disj_polls,
        "must stop mid-regroup: stopped_d={stopped_d}, total={total_disj_polls}"
    );

    // Part C: wide edit (one `EquivalentClasses` axiom with 128 classes, so 1 <= patch_bound)
    // cancelled inside the `patch_covers` preflight propagates without entering `Index::patch`.
    let (mut sat_p, warm_p) = kept("SubClassOf(:A :B)");
    let mut wide_p = String::from("SubClassOf(:A :B)\nSubClassOf(:H :A)\nEquivalentClasses(");
    for i in 0..128 {
        if i > 0 {
            wide_p.push(' ');
        }
        wide_p.push_str(&format!(":P{i}"));
    }
    wide_p.push_str(")\n");
    let now_p = kinds(&wide_p);
    let _pf = retained_norm::Scoped::set(&index::PREFLIGHT_POLLS, 0);
    let _pp = retained_norm::Scoped::set(&index::PATCH_POLLS, 0);
    let p_pre = index_patches();
    let cancel_pre = Limits {
        cancelled: Some(std::sync::Arc::new(|| {
            index::PREFLIGHT_POLLS.with(|c| c.get()) >= 2
        })),
        ..lim(1)
    };
    let err_p = edit_with(&mut sat_p, &warm_p, &now_p, &cancel_pre).unwrap_err();
    assert!(matches!(err_p, Error::Cancelled), "got {err_p:?}");
    assert!(
        index::PREFLIGHT_POLLS.with(|c| c.get()) >= 2,
        "preflight polled across the wide edit"
    );
    assert_eq!(
        index::PATCH_POLLS.with(|c| c.get()),
        0,
        "stopped preflight must not enter Index::patch"
    );
    assert_eq!(index_patches(), p_pre);
}

#[test]
fn retain_estimate_covers_phase1_individuals() {
    let ax = index::Axioms::default();
    let est = retained_norm::RetainedNorm::retain_estimate(&ax, &[], 1000, 500, 1000);
    let phase1 = dl_clause::hash_table_bytes(1000, std::mem::size_of::<usize>())
        + 500 * 4
        + 500 * 4
        + 1000 * 4;
    assert!(
        est >= phase1,
        "retain_estimate ({est}) must cover Phase 1 seen + stamps + mentions + individuals ({phase1})"
    );
}

#[test]
fn patch_norm_toggles_in_place_and_polls_wide_edit() {
    let mut eq = String::from("EquivalentClasses(");
    for i in 0..4097 {
        if i > 0 {
            eq.push(' ');
        }
        eq.push_str(&format!(":W{i}"));
    }
    eq.push(')');
    let added_ax = kinds(&eq);
    let added_refs: Vec<&AxiomKind> = added_ax.iter().collect();

    // Uncapped run: single in-place buffer (no doubling past 4097) and count total polls.
    let (mut sat, warm) = kept("SubClassOf(:A :B)");
    let mut all_refs: Vec<&AxiomKind> = warm.iter().collect();
    all_refs.extend(added_refs.iter().copied());
    let poll_count = std::sync::Arc::new(AtomicUsize::new(0));
    let pc = poll_count.clone();
    let count_lim = Limits {
        cancelled: Some(std::sync::Arc::new(move || {
            pc.fetch_add(1, Ordering::SeqCst);
            false
        })),
        ..lim(1)
    };
    let r = sat.retained_norm.take().expect("retained norm");
    let budget = numeric::Budget::new(&count_lim, r.bytes(), None);
    sat.interner.ranges.begin(budget);
    let patched = sat
        .patch_norm(
            r,
            &all_refs,
            Changes {
                added: &added_refs,
                removed: &[],
            },
            &count_lim,
        )
        .unwrap()
        .expect("patched norm");
    sat.interner.ranges.end();
    assert_eq!(patched.toggles.len(), 4097);
    assert!(
        patched.toggles.capacity() <= 4097,
        "toggles must filter held_before in place without doubling: cap={}",
        patched.toggles.capacity()
    );
    let total_polls = poll_count.load(Ordering::SeqCst);
    assert!(
        total_polls >= 4,
        "patch_norm must poll inside the held_before and toggles loops across > POLL_STEP entries, got {total_polls}"
    );

    // Cancelling at the final poll (inside the post-apply in-place toggles loop) stops promptly.
    let (mut sat2, warm2) = kept("SubClassOf(:A :B)");
    let mut all_refs2: Vec<&AxiomKind> = warm2.iter().collect();
    all_refs2.extend(added_refs.iter().copied());
    let seen = std::sync::Arc::new(AtomicUsize::new(0));
    let s2 = seen.clone();
    let cancel_lim = Limits {
        cancelled: Some(std::sync::Arc::new(move || {
            s2.fetch_add(1, Ordering::SeqCst) + 1 >= total_polls
        })),
        ..lim(1)
    };
    let r2 = sat2.retained_norm.take().expect("retained norm");
    let budget2 = numeric::Budget::new(&cancel_lim, r2.bytes(), None);
    sat2.interner.ranges.begin(budget2);
    let err = sat2
        .patch_norm(
            r2,
            &all_refs2,
            Changes {
                added: &added_refs,
                removed: &[],
            },
            &cancel_lim,
        )
        .err()
        .expect("must cancel inside toggles loop");
    sat2.interner.ranges.end();
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
}

#[test]
fn patch_fallback_refuses_oversized_full_build() {
    let (mut sat, warm) = kept("SubClassOf(:A :B)\nDisjointClasses(:A :C)");
    let next = kinds("SubClassOf(:A :B)\nDisjointClasses(:A :C)\nDisjointClasses(:B :D)");
    let _miss = retained_norm::Scoped::set(&index::PATCH_MISS, true);
    let _extra = retained_norm::Scoped::set(
        &index::BUILD_SPAN_EXTRA,
        Some((index::SpanGuard::DisjointMembers, u32::MAX as usize)),
    );
    let _last = retained_norm::Scoped::set(&index::LAST_SPAN_REFUSAL, None);
    let err = edit_with(&mut sat, &warm, &next, &lim(1)).unwrap_err();
    assert!(
        !index::PATCH_MISS.with(|c| c.get()),
        "the patch must run and consume PATCH_MISS to trigger the full-build fallback"
    );
    assert_eq!(
        index::LAST_SPAN_REFUSAL.with(|c| c.get()),
        Some(index::SpanGuard::DisjointMembers),
        "fallback full build must refuse at the early disjointness membership guard"
    );
    assert!(
        matches!(
            err,
            Error::Memory {
                used: usize::MAX,
                ..
            }
        ),
        "oversized full-build fallback must return a controlled memory refusal, got {err:?}"
    );
}

#[test]
fn parallel_remap_propagates_a_one_shot_stop_inside_wide_operands() {
    use std::sync::Arc;

    for field in ["chain", "objects", "data", "disjoint", "subs"] {
        let mut outs = [Normalized::default(), Normalized::default()];
        for out in &mut outs {
            let wide = vec![0; 8 * RANGE_POLL_STEP];
            match field {
                "chain" => out.ax.chains.push((wide, 0)),
                "disjoint" => out.ax.disjoint.push(wide),
                "subs" => out.ax.subs = vec![(0, 0); wide.len()],
                _ => {
                    let (objects, data) = if field == "objects" {
                        (wide, Vec::new())
                    } else {
                        (Vec::new(), wide)
                    };
                    out.ax.keys.push(index::Key {
                        class: 0,
                        objects,
                        data,
                    });
                }
            }
        }
        let maps = [(vec![1], vec![1]), (vec![1], vec![1])];
        let seen = AtomicUsize::new(0);
        // Two initial worker polls and a final caller poll alone cannot
        // observe the fourth, non-sticky cancellation.
        let limits = Limits {
            cancelled: Some(Arc::new(move || seen.fetch_add(1, Ordering::Relaxed) == 3)),
            ..lim(2)
        };
        assert_eq!(
            remap_chunks(&mut outs, &maps, 2, &limits),
            Err(Error::Cancelled),
            "{field}"
        );
    }
}

#[test]
fn wide_disjoint_remap_polls_inside_the_sort_and_coalescing_pass() {
    let width = 4 * RANGE_POLL_STEP;
    let mut ax = Axioms {
        disjoint: vec![vec![0; width]],
        ..Default::default()
    };
    let mut visits = 0;
    let mut stop = || {
        visits += 1;
        if visits > width + 32 {
            Err(Error::Timeout)
        } else {
            Ok(())
        }
    };
    assert_eq!(ax.remap(&[1], &[], &mut stop), Err(Error::Timeout));
    let mut merged = Axioms::default();
    let mut visits = 0;
    assert_eq!(
        merged.append_mapped(ax, &mut || {
            visits += 1;
            if visits > 32 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        }),
        Err(Error::Cancelled)
    );
    assert_eq!(merged.subs.len(), 31);
}
