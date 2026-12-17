//! Parity tests for incremental EL normalization (roadmap item 1254): every
//! incremental edit's classification must equal a fresh full run over the same
//! axioms. Covers additions, removals, re-additions, shared expressions, the
//! last mention of a class, mixed edits, disjointness, and a larger ontology.
//! The first edit of a classifier normalizes every axiom and keeps them, so each
//! test makes a warm-up edit first and the edit it checks patches the kept state.

use sparkles_owl::classify::{Classification, Classifier, Limits};
use sparkles_owl::model::*;

fn c(s: &str) -> Class {
    Class::new(format!("http://ex.org/{s}"))
}
fn p(s: &str) -> ObjectPropertyExpression {
    ObjectProperty::new(format!("http://ex.org/{s}")).into()
}
fn ax(k: AxiomKind) -> Axiom {
    Axiom::new(k)
}

fn lim() -> Limits {
    Limits {
        threads: 1,
        ..Limits::default()
    }
}

fn run(k: &mut Classifier) -> Classification {
    k.classify(&lim()).expect("classification")
}

fn fresh(axioms: &[Axiom]) -> Classification {
    run(&mut Classifier::of(axioms))
}

/// Adds and removes an unrelated axiom, so that the classifier keeps its normalized
/// axioms for the next edit.
fn warm(k: &mut Classifier) {
    let w = ax(AxiomKind::SubClassOf(c("W1").into(), c("W2").into()));
    k.add([&w]);
    run(k);
    k.remove([&w]);
    run(k);
}

#[test]
fn single_add_remove_parity() {
    let base: Vec<Axiom> = vec![
        ax(AxiomKind::SubClassOf(c("A").into(), c("B").into())),
        ax(AxiomKind::SubClassOf(c("B").into(), c("C").into())),
        ax(AxiomKind::SubClassOf(
            c("D").into(),
            ClassExpression::some(p("r"), c("A")),
        )),
    ];
    let extra = ax(AxiomKind::SubClassOf(c("E").into(), c("A").into()));

    let mut kept = Classifier::of(&base);
    run(&mut kept);
    warm(&mut kept);

    kept.add([&extra]);
    let kept_out = run(&mut kept);
    let mut with = base.clone();
    with.push(extra.clone());
    assert_eq!(kept_out.taxonomy, fresh(&with).taxonomy, "add parity");

    kept.remove([&extra]);
    let kept_out = run(&mut kept);
    assert_eq!(kept_out.taxonomy, fresh(&base).taxonomy, "remove parity");
}

#[test]
fn duplicate_axiom_remove_one() {
    let dup = ax(AxiomKind::SubClassOf(c("A").into(), c("B").into()));
    let base: Vec<Axiom> = vec![dup.clone(), dup.clone()];

    let mut kept = Classifier::of(&base);
    run(&mut kept);
    warm(&mut kept);

    kept.remove([&dup]);
    let kept_out = run(&mut kept);
    assert_eq!(
        kept_out.taxonomy,
        fresh(std::slice::from_ref(&dup)).taxonomy,
        "one copy removed"
    );
}

#[test]
fn remove_last_mention_of_class() {
    let base: Vec<Axiom> = vec![
        ax(AxiomKind::SubClassOf(c("A").into(), c("B").into())),
        ax(AxiomKind::SubClassOf(c("C").into(), c("D").into())),
    ];
    let removed = ax(AxiomKind::SubClassOf(c("C").into(), c("D").into()));

    let mut kept = Classifier::of(&base);
    run(&mut kept);
    warm(&mut kept);
    kept.remove([&removed]);

    let kept_out = run(&mut kept);
    let target = [ax(AxiomKind::SubClassOf(c("A").into(), c("B").into()))];
    assert_eq!(
        kept_out.taxonomy,
        fresh(&target).taxonomy,
        "last mention removed"
    );
}

#[test]
fn mixed_add_remove_parity() {
    let base: Vec<Axiom> = vec![
        ax(AxiomKind::SubClassOf(c("A").into(), c("B").into())),
        ax(AxiomKind::SubClassOf(c("B").into(), c("C").into())),
        ax(AxiomKind::SubClassOf(c("D").into(), c("E").into())),
    ];
    let removed = ax(AxiomKind::SubClassOf(c("D").into(), c("E").into()));
    let added = ax(AxiomKind::SubClassOf(c("F").into(), c("A").into()));

    let mut kept = Classifier::of(&base);
    run(&mut kept);
    warm(&mut kept);
    kept.remove([&removed]);
    kept.add([&added]);

    let kept_out = run(&mut kept);
    let target = vec![
        ax(AxiomKind::SubClassOf(c("A").into(), c("B").into())),
        ax(AxiomKind::SubClassOf(c("B").into(), c("C").into())),
        ax(AxiomKind::SubClassOf(c("F").into(), c("A").into())),
    ];
    assert_eq!(
        kept_out.taxonomy,
        fresh(&target).taxonomy,
        "mixed edit parity"
    );
}

#[test]
fn intersection_and_existential_parity() {
    let base: Vec<Axiom> = vec![
        ax(AxiomKind::SubClassOf(
            ClassExpression::and([c("A").into(), c("B").into()]),
            c("C").into(),
        )),
        ax(AxiomKind::SubClassOf(
            c("D").into(),
            ClassExpression::some(p("r"), c("C")),
        )),
    ];
    let extra = ax(AxiomKind::SubClassOf(
        ClassExpression::some(p("r"), c("A")),
        c("E").into(),
    ));

    let mut kept = Classifier::of(&base);
    run(&mut kept);
    warm(&mut kept);
    kept.add([&extra]);

    let kept_out = run(&mut kept);
    let mut with = base.clone();
    with.push(extra.clone());
    assert_eq!(
        kept_out.taxonomy,
        fresh(&with).taxonomy,
        "complex expression parity"
    );
}

#[test]
fn disjoint_classes_parity() {
    let base: Vec<Axiom> = vec![
        ax(AxiomKind::SubClassOf(c("A").into(), c("B").into())),
        ax(AxiomKind::DisjointClasses(
            vec![c("B").into(), c("C").into()].into(),
        )),
    ];
    let extra = ax(AxiomKind::DisjointClasses(
        vec![c("D").into(), c("E").into()].into(),
    ));

    let mut kept = Classifier::of(&base);
    run(&mut kept);
    warm(&mut kept);
    kept.add([&extra]);

    let kept_out = run(&mut kept);
    let mut with = base.clone();
    with.push(extra.clone());
    assert_eq!(kept_out.taxonomy, fresh(&with).taxonomy, "disjoint parity");
}

#[test]
fn re_add_after_remove() {
    let base: Vec<Axiom> = vec![
        ax(AxiomKind::SubClassOf(c("A").into(), c("B").into())),
        ax(AxiomKind::SubClassOf(c("B").into(), c("C").into())),
    ];
    let toggled = ax(AxiomKind::SubClassOf(c("D").into(), c("A").into()));

    let mut kept = Classifier::of(&base);
    run(&mut kept);
    warm(&mut kept);

    kept.add([&toggled]);
    run(&mut kept);
    warm(&mut kept);
    kept.remove([&toggled]);

    let kept_out = run(&mut kept);
    assert_eq!(
        kept_out.taxonomy,
        fresh(&base).taxonomy,
        "re-add after remove parity"
    );
}

#[test]
fn many_axioms_parallel_threshold() {
    let base: Vec<Axiom> = (0..100)
        .map(|i| {
            ax(AxiomKind::SubClassOf(
                c(&format!("C{i}")).into(),
                c(&format!("C{}", i / 2)).into(),
            ))
        })
        .collect();
    let extra = ax(AxiomKind::SubClassOf(c("X").into(), c("C50").into()));

    let mut kept = Classifier::of(&base);
    run(&mut kept);
    warm(&mut kept);
    kept.add([&extra]);

    let kept_out = run(&mut kept);
    let mut with = base.clone();
    with.push(extra.clone());
    assert_eq!(
        kept_out.taxonomy,
        fresh(&with).taxonomy,
        "many axioms parity"
    );
}

#[test]
fn shared_lookup_outlives_an_old_readers_lease_after_an_edge_edit() {
    use std::sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    };

    let mut held: Vec<Axiom> = (0..512)
        .map(|i| {
            ax(AxiomKind::SubClassOf(
                c(&format!("C{i}")).into(),
                c("Root").into(),
            ))
        })
        .collect();
    let mut kept = Classifier::of(&held);
    run(&mut kept);
    let edit = ax(AxiomKind::SubClassOf(c("C0").into(), c("C1").into()));
    kept.add([&edit]);
    let old = run(&mut kept).taxonomy;
    let domain = sparkles_budget::MemoryDomain::new();
    let live = Arc::new(AtomicU64::new(0));
    let reserve = Arc::clone(&live);
    let release = Arc::clone(&live);
    let parent = domain.parent(
        move |bytes| {
            reserve.fetch_add(bytes, Ordering::SeqCst);
            Ok(())
        },
        move |bytes| {
            release.fetch_sub(bytes, Ordering::SeqCst);
        },
    );
    let bytes = old.estimated_bytes() as u64;
    old.keep_shared_memory(Arc::new(parent.reserve(bytes).unwrap()));
    kept.remove([&edit]);
    let current = run(&mut kept).taxonomy;
    assert!(std::ptr::eq(old.lookup_entries(), current.lookup_entries()));
    assert!(old.is_subclass(&c("C0"), &c("C1")));
    assert!(!current.is_subclass(&c("C0"), &c("C1")));
    assert_eq!(current, fresh(&held).taxonomy);
    assert_eq!(live.load(Ordering::SeqCst), bytes);
    drop(old);
    assert_eq!(live.load(Ordering::SeqCst), 0);
    assert_eq!(current, fresh(&held).taxonomy);
    let shared = size_of_val(current.lookup_entries());
    eprintln!("reader lease {bytes} -> 0 bytes, lookup payload {shared} bytes");
    // Force a new partition after the lease is gone. The old lookup must
    // remain valid even when the current classifier and its cache go away.
    let back = ax(AxiomKind::SubClassOf(c("C1").into(), c("C0").into()));
    kept.add([&edit, &back]);
    held.extend([edit, back]);
    assert_eq!(run(&mut kept).taxonomy, fresh(&held).taxonomy);
    drop(kept);
    assert_ne!(current.node_of(&c("C0")), current.node_of(&c("C1")));
}
