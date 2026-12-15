//! A filler with a long list of negative existential restrictions gives the list to every
//! context that derives the filler. `owl:Thing` under hundreds of property domains is such
//! a filler, and every context derives it. A context that holds no other propagation reads
//! the index's shared copy of the list, and the first propagation of another filler copies
//! the list into the context. The answers are those of a context that copies from the
//! start.

use super::index::SHARED_EXIST;
use super::{Limits, Saturation};
use crate::model::*;
use crate::ofn_read;

fn doc(body: &str) -> Vec<Axiom> {
    ofn_read::parse(&format!(
        "Prefix(:=<http://ex.org/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
    ))
    .unwrap()
    .axioms
}

fn class(n: &str) -> Class {
    Class::new(format!("http://ex.org/{n}"))
}

/// `domains` properties `p{i}` with the domain `D{i}`, a class `A{i}` with a successor
/// over each of the first eight, a class `S` with a successor over a subproperty of
/// `p0`, and a filler `Own` with a propagation of its own.
fn domains(domains: usize) -> Vec<Axiom> {
    let mut body = String::new();
    for i in 0..domains {
        body.push_str(&format!("ObjectPropertyDomain(:p{i} :D{i})\n"));
    }
    for i in 0..8 {
        body.push_str(&format!(
            "SubClassOf(:A{i} ObjectSomeValuesFrom(:p{i} :B))\n"
        ));
    }
    body.push_str(
        "SubObjectPropertyOf(:sub :p0)
         SubClassOf(:S ObjectSomeValuesFrom(:sub :B))
         SubClassOf(ObjectSomeValuesFrom(:q :Own) :Q)
         SubClassOf(:T ObjectSomeValuesFrom(:q :Own))
         SubClassOf(:T ObjectSomeValuesFrom(:p1 :Own))",
    );
    doc(&body)
}

/// Classifies the axioms and gives the number of contexts that read a shared list, the
/// number that hold a list of their own, and the entries the contexts hold themselves.
fn run(axioms: &[Axiom], threads: usize) -> (super::Taxonomy, usize, usize, usize) {
    let refs: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads,
        ..Limits::default()
    };
    let mut sat = Saturation::new();
    let out = sat.classify(&refs, None, &limits).unwrap();
    assert!(out.complete);
    let (mut shared, mut own, mut held) = (0, 0, 0);
    for cell in sat.ctx.iter() {
        let Some(c) = cell.get() else { continue };
        let st = c.st.lock();
        if !st.init || st.bottom {
            continue;
        }
        if st.props.is_shared() {
            shared += 1;
            assert_eq!(st.props.capacity(), 0);
        } else if !st.props.is_empty() {
            own += 1;
        }
        held += st.props.capacity();
    }
    (out.taxonomy, shared, own, held)
}

fn below(t: &super::Taxonomy, sub: &str, sup: &str) -> bool {
    let (Some(x), Some(y)) = (t.node_of(&class(sub)), t.node_of(&class(sup))) else {
        panic!("{sub} and {sup} are classes of the taxonomy");
    };
    let mut todo = vec![x];
    let mut seen = vec![false; t.nodes().len()];
    while let Some(n) = todo.pop() {
        if n == y {
            return true;
        }
        if !std::mem::replace(&mut seen[n], true) {
            todo.extend(t.node(n).parents.iter().copied());
        }
    }
    false
}

#[test]
fn contexts_read_the_shared_list_of_a_long_filler() {
    let axioms = domains(SHARED_EXIST);
    for threads in [1, 4] {
        let (tax, shared, own, held) = run(&axioms, threads);
        // every domain reaches the class with a successor over its property
        for i in 0..8 {
            assert!(below(&tax, &format!("A{i}"), &format!("D{i}")), "A{i}");
            assert!(!below(&tax, &format!("A{i}"), &format!("D{}", (i + 1) % 8)));
        }
        assert!(below(&tax, "S", "D0"), "over the subproperty");
        assert!(!below(&tax, "S", "D1"));
        // the filler with a propagation of its own gives both
        assert!(below(&tax, "T", "Q"));
        assert!(below(&tax, "T", "D1"));
        assert!(!below(&tax, "T", "D0"));
        // Every context derives owl:Thing. All but the context of `Own` read the shared
        // list, and `Own` holds the list with its own propagation after it.
        assert!(shared >= 8 + SHARED_EXIST, "{shared} contexts share");
        assert_eq!(own, 1, "only the context of Own copies");
        assert!(
            (SHARED_EXIST + 1..4 * SHARED_EXIST).contains(&held),
            "{held}"
        );
    }
}

#[test]
fn a_shorter_list_is_copied_and_gives_the_same_answers() {
    let long = domains(SHARED_EXIST);
    let short = domains(SHARED_EXIST - 1);
    let (tax_long, ..) = run(&long, 1);
    let (tax, shared, own, _) = run(&short, 1);
    assert_eq!(shared, 0);
    assert!(own >= 8 + SHARED_EXIST - 1);
    for i in 0..8 {
        for j in 0..8 {
            let (a, d) = (format!("A{i}"), format!("D{j}"));
            assert_eq!(below(&tax, &a, &d), below(&tax_long, &a, &d), "{a} {d}");
            assert_eq!(below(&tax, &a, &d), i == j);
        }
    }
    assert!(below(&tax, "T", "Q") && below(&tax, "T", "D1") && below(&tax, "S", "D0"));
}
