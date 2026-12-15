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

#[test]
fn shared_propagations_copy_once_into_the_admitted_buffer() {
    let axioms = domains(SHARED_EXIST);
    let refs: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let mut sat = Saturation::new();
    sat.classify(&refs, None, &Limits::default()).unwrap();
    let list = sat
        .index
        .as_ref()
        .unwrap()
        .shared_exist(super::index::TOP)
        .unwrap();
    for exact in [false, true] {
        let mut props = super::saturate::Props::default();
        props.share(list);
        let (_, sample) = super::numeric::tests::measure(|| {
            if exact {
                props.reserve_exact(1);
            } else {
                props.reserve(1);
            }
            props.push((0, 0));
        });
        assert_eq!(sample.peak, (SHARED_EXIST + 1) * size_of::<(u32, u32)>());
        assert_eq!(props.capacity(), SHARED_EXIST + 1);
    }
}

#[test]
fn incremental_propagation_keeps_shared_lists_charged_across_index_changes() {
    use super::{Classifier, retained_norm};
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut axioms = domains(SHARED_EXIST);
    let mut k = Classifier::of(&axioms);
    assert!(k.classify(&limits).unwrap().complete);
    let props = |k: &Classifier, name: &str| {
        let e = k.sat.met_class_ex(class(name).as_str()).unwrap();
        k.sat.ctx[e as usize].get().unwrap().st.lock().props.clone()
    };
    assert!(props(&k, "B").is_shared());
    let initial = props(&k, "D0").as_ptr();
    let before = retained_norm::INDEX_PATCHES.with(|n| n.get());
    let diff = retained_norm::DIFF_ADDITIVE_RUNS.with(|n| n.get());
    let add = doc("SubClassOf(ObjectSomeValuesFrom(:p0 :B) :Q)");
    k.add(&add);
    axioms.extend(add);
    let out = k.classify(&limits).unwrap();
    assert!(out.complete && out.stats.incremental);
    assert_eq!(retained_norm::INDEX_PATCHES.with(|n| n.get()), before + 1);
    assert_eq!(
        retained_norm::DIFF_ADDITIVE_RUNS.with(|n| n.get()),
        diff + 1
    );
    assert!(below(&out.taxonomy, "A0", "Q"));
    assert_eq!(out.taxonomy, run(&axioms, 1).0);
    let owned = props(&k, "B");
    assert!(!owned.is_shared());
    assert_eq!(owned.len(), SHARED_EXIST + 1);
    assert_eq!(props(&k, "D0").as_ptr(), initial);
    assert!(
        k.sat
            .index
            .as_ref()
            .unwrap()
            .shared_exist(super::index::TOP)
            .is_none()
    );

    // A new role rebuilds the index. Unaffected contexts still read the first
    // list even while the new index offers a different allocation.
    let add = doc("SubClassOf(:New ObjectSomeValuesFrom(:new :B))");
    k.add(&add);
    axioms.extend(add);
    let out = k.classify(&limits).unwrap();
    assert!(out.complete && out.stats.incremental);
    assert_eq!(out.taxonomy, run(&axioms, 1).0);
    assert_eq!(props(&k, "D0").as_ptr(), initial);
    let new = k
        .sat
        .index
        .as_ref()
        .unwrap()
        .shared_exist(super::index::TOP)
        .unwrap();
    assert_ne!(new.entries.as_ptr(), initial);
    let before = k.sat.interner.bytes();
    k.sat.ctx.clear();
    assert_eq!(
        before - k.sat.interner.bytes(),
        size_of_val(&*new.entries)
            + super::index::arc_payload_bytes::<super::index::SharedExist>().unwrap()
    );
}

#[test]
fn shared_exist_admission_keeps_live_counts_charged() {
    use super::index::{Axioms, Index, Interner, TOP, normalize};
    use super::numeric::Budget;

    let axioms = domains(SHARED_EXIST);
    let refs: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();

    let build = |counted: bool, max_memory: Option<usize>| {
        let mut it = Interner::new();
        let mut ax = Axioms::default();
        for a in &refs {
            assert!(normalize(a, &mut it, &mut ax).is_none());
        }
        let limits = Limits {
            max_memory,
            ..Limits::default()
        };
        let budget = Budget::new(&limits, 0, None);
        it.ranges.begin(budget.clone());
        let ix = Index::build_counted(&mut ax, &mut it, max_memory, &|| false, counted).unwrap();
        let peak = budget.peak();
        it.ranges.end();
        (ix, peak)
    };

    let (full, full_peak) = build(true, None);
    assert!(full.counts.is_some());
    assert!(full.shared_exist(TOP).is_some());

    // A budget one byte below the combined peak still admits occurrence counts
    // on its own and shared lists on their own (without counts), but must refuse
    // sharing once the live occurrence counts are already charged.
    let cap = full_peak - 1;
    let (tight_counted, tight_peak) = build(true, Some(cap));
    assert!(tight_counted.counts.is_some(), "counts fit under cap");
    assert!(
        tight_counted.shared_exist(TOP).is_none(),
        "sharing must be refused while live counts remain charged"
    );
    assert!(tight_peak <= cap, "peak {tight_peak} exceeded cap {cap}");

    let (tight_uncounted, uncounted_peak) = build(false, Some(cap));
    assert!(tight_uncounted.counts.is_none());
    assert!(
        tight_uncounted.shared_exist(TOP).is_some(),
        "sharing alone fits under the same cap"
    );
    assert!(
        uncounted_peak <= cap,
        "uncounted peak {uncounted_peak} exceeded cap {cap}"
    );
}
