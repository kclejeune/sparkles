//! Structural oracle for the normalized axioms that kept OWL 2 EL runs patch (roadmap
//! item 1254). After each edit, the patched state must give the same normalized axioms,
//! the same met classes and individuals, and an index whose tables and rules agree in
//! both directions with a normalization of every held axiom over the same interner.

use super::*;

fn kinds(body: &str) -> Vec<AxiomKind> {
    crate::ofn_read::parse(&format!(
        "Prefix(:=<urn:norm:>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nPrefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)\nOntology(\n{body}\n)"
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
    let fresh = Saturation::new()
        .classify(&refs, None, &lim(threads))
        .expect("fresh run");
    assert_eq!(out.taxonomy, fresh.taxonomy, "taxonomy parity");
    assert_eq!(out.consistent, fresh.consistent);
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
    let refs: Vec<&AxiomKind> = now.iter().collect();
    assert!(
        sat.retained_norm.is_some(),
        "the run keeps its normalized axioms"
    );
    let none = Vec::new();
    let orig = sat.index.take();
    // the patch with an empty edit, as a kept run gives it
    let before = patches();
    let (ax_a, ix_a, _, out_a, vis_a) = sat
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
            }),
        )
        .expect("patched build");
    assert_eq!(patches(), before + 1, "the oracle's build patched");
    let met_a = met_ids(&sat.interner.met);
    let ind_a = met_ids(&sat.interner.met_individuals);
    let kept = sat.retained_norm.take().expect("patch keeps the state");
    // every axiom normalized again over the same interner
    let (ax_b, ix_b, _, out_b, vis_b) = sat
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
    sat.retained_norm = Some(kept);
    drop(ix_a);
    sat.index = orig;
}

/// Runs the edits `steps` from `base`, checking every step against a fresh run and the
/// oracle, and returns the number of kept runs that patched.
fn sequence(base: &str, steps: &[&str], threads: usize) -> usize {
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
    // more axioms than the test's parallel threshold, on two threads
    let mut base = String::new();
    for i in 0..(2 * PARALLEL_AXIOMS) {
        base.push_str(&format!(
            "SubClassOf(:C{i} :C{})\nSubClassOf(:D{i} ObjectSomeValuesFrom(:r :C{i}))\n",
            i / 2
        ));
    }
    let steps = [
        format!("{base}SubClassOf(:X :C3)"),
        format!("{base}SubClassOf(:X :C3)\nSubClassOf(:Y :X)"),
        base.clone(),
    ];
    let steps: Vec<&str> = steps.iter().map(String::as_str).collect();
    assert_eq!(sequence(&base, &steps, 2), steps.len() - 1);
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
    // an assertion names an individual
    assert_eq!(
        step(
            &mut sat,
            &mut held,
            with(&["SubClassOf(:H :A)", "ClassAssertion(:A :a)"])
        ),
        0
    );
    assert!(sat.retained_norm.is_some());
    oracle(&mut sat, &held.clone());
    // a role axiom starts the run again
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
        retained_norm::EXTRA_ESTIMATE.with(|c| c.set(extra));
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
        retained_norm::EXTRA_ESTIMATE.with(|c| c.set(0));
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
