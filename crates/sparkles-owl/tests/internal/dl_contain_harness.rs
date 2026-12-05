//! Shared fixtures, HermiT oracle helpers, and runner assertions for DL containment
//! tests (`dl_ground_body_cut_contain` and `dl_marker_diag_contain`).

use sparkles_owl::classify::{
    Classifier, Consistency, Expansion, Limits, Taxonomy, Tier, marker_test_mode,
};
use sparkles_owl::model::{Axiom, AxiomKind, Class, Entity};
use std::collections::BTreeSet;

/// Minimal 7-axiom reproduction (`z1n.ofn`) that expands 255x without Layer 1 under
/// `SELECT_GROUND=0`. HermiT 1.4.5 oracle: consistent, no non-trivial named subsumptions.
pub(super) const Z1N: &str = "Prefix(:=<http://example.org/pf3#>)
Ontology(<http://example.org/pf3>
Declaration(Class(:K))
Declaration(Class(:B))
Declaration(Class(:D))
Declaration(Class(:Ans))
Declaration(Class(:G))
Declaration(ObjectProperty(:p))
Declaration(ObjectProperty(:r))
Declaration(NamedIndividual(:a))
Declaration(NamedIndividual(:b))
Declaration(NamedIndividual(:c))
Declaration(Class(:Z))
Declaration(Class(:H))
Declaration(ObjectProperty(:s))
SubClassOf(:K ObjectUnionOf(ObjectOneOf(:b) ObjectHasValue(:p :a)))
SubClassOf(:K ObjectAllValuesFrom(:p :B))
SubClassOf(:B ObjectSomeValuesFrom(:r :D))
SubClassOf(:D ObjectOneOf(:b))
SubClassOf(:Z ObjectSomeValuesFrom(:s :K))
SubClassOf(ObjectSomeValuesFrom(:p ObjectSomeValuesFrom(:r ObjectOneOf(:c))) :H)
SubClassOf(:Z ObjectAllValuesFrom(:s ObjectOneOf(:c)))
)";

/// Genuine two-selected-premise R1 fixture (`MEET`, item 1220): at K's successor D, both
/// premises `B(v) -> F(x)` and `B2(w) -> F2(x)` carry ground bodies (`gbody=true, sel=false`)
/// and must meet in Hyper over `x` (`partners_x`) to derive `K ⊑ Ans`. HermiT 1.4.5 oracle:
/// consistent, `K ⊑ Ans`.
pub(super) const R1_MEET: &str = "Prefix(:=<http://example.org/r1m#>)
Ontology(<http://example.org/r1m>
Declaration(Class(:K))
Declaration(Class(:D))
Declaration(Class(:B))
Declaration(Class(:B2))
Declaration(Class(:F))
Declaration(Class(:F2))
Declaration(Class(:G))
Declaration(Class(:Ans))
Declaration(Class(:Q))
Declaration(Class(:Q1))
Declaration(Class(:Q2))
Declaration(ObjectProperty(:r))
Declaration(ObjectProperty(:s))
Declaration(ObjectProperty(:s2))
Declaration(ObjectProperty(:t))
Declaration(NamedIndividual(:v))
Declaration(NamedIndividual(:w))
SubClassOf(:Q ObjectUnionOf(:Q1 :Q2))
SubClassOf(:K ObjectSomeValuesFrom(:r :D))
SubClassOf(ObjectSomeValuesFrom(:s :B) :F)
SubClassOf(ObjectSomeValuesFrom(:s2 :B2) :F2)
SubClassOf(ObjectSomeValuesFrom(:r :G) :Ans)
SubClassOf(:K ObjectSomeValuesFrom(:t ObjectIntersectionOf(ObjectOneOf(:v) :B)))
SubClassOf(:K ObjectSomeValuesFrom(:t ObjectIntersectionOf(ObjectOneOf(:w) :B2)))
SubClassOf(:D ObjectHasValue(:s :v))
SubClassOf(:D ObjectHasValue(:s2 :w))
SubClassOf(ObjectIntersectionOf(:F :F2) :G)
)";

/// Genuine two-selected-premise Fc-Pred R1 fixture (`h41f`, item 1220): two ground-bodied
/// (`gbody=true, sel=false`) universals over `f_e(v)` must meet in `root_pred`
/// (`pred_partners`) to derive `K ⊑ Ans`. HermiT 1.4.5 oracle: consistent, `K ⊑ Ans`,
/// `Z ⊑ W`.
pub(super) const R1_H41F: &str = "Prefix(:=<http://example.org/r1f#>)
Ontology(<http://example.org/r1f>
Declaration(Class(:K))
Declaration(Class(:D))
Declaration(Class(:B))
Declaration(Class(:B2))
Declaration(Class(:F))
Declaration(Class(:F2))
Declaration(Class(:W))
Declaration(Class(:Ans))
Declaration(Class(:Q))
Declaration(Class(:Q1))
Declaration(Class(:Q2))
Declaration(Class(:E))
Declaration(Class(:A))
Declaration(Class(:A2))
Declaration(Class(:G))
Declaration(Class(:Z))
Declaration(ObjectProperty(:t))
Declaration(ObjectProperty(:r))
Declaration(ObjectProperty(:s))
Declaration(ObjectProperty(:e))
Declaration(NamedIndividual(:v))
SubClassOf(:K ObjectSomeValuesFrom(:t ObjectIntersectionOf(ObjectOneOf(:v) :B :B2)))
SubClassOf(:K ObjectSomeValuesFrom(:r :D))
SubClassOf(:D ObjectHasValue(:s :v))
SubClassOf(ObjectSomeValuesFrom(:s :B) :F)
SubClassOf(ObjectSomeValuesFrom(:s :B2) :F2)
SubClassOf(ObjectSomeValuesFrom(:r :W) :Ans)
SubClassOf(:Q ObjectUnionOf(:Q1 :Q2))
ClassAssertion(ObjectSomeValuesFrom(:e :E) :v)
SubClassOf(:F ObjectUnionOf(:Z ObjectAllValuesFrom(:s ObjectAllValuesFrom(:e :A))))
SubClassOf(:F2 ObjectUnionOf(:Z ObjectAllValuesFrom(:s ObjectAllValuesFrom(:e :A2))))
SubClassOf(ObjectSomeValuesFrom(:e ObjectIntersectionOf(:A :A2)) :G)
SubClassOf(ObjectSomeValuesFrom(:s :G) :W)
SubClassOf(:Z :W)
)";

/// Query-form `x ≈ u` Eq/Factor fixture (`s5e`, item 1220 `s5b`): under `SELECT_GROUND=0`,
/// `Stored::gbody` must NOT block mixed non-local `x ≈ u` Eq/Factor (`Stored::sel` stays
/// false). HermiT 1.4.5 oracle: consistent, `K ⊑ Ans`, `Z ⊑ Cq`.
pub(super) const S5B_S5E: &str = "Prefix(:=<http://example.org/s5e#>)
Ontology(<http://example.org/s5e>
Declaration(Class(:K))
Declaration(Class(:S))
Declaration(Class(:M))
Declaration(Class(:N))
Declaration(Class(:Z))
Declaration(Class(:W))
Declaration(Class(:B))
Declaration(Class(:D))
Declaration(Class(:Cq))
Declaration(Class(:Ans))
Declaration(ObjectProperty(:r))
Declaration(ObjectProperty(:s))
Declaration(ObjectProperty(:p))
Declaration(ObjectProperty(:t))
Declaration(NamedIndividual(:u))
Declaration(NamedIndividual(:v))
SubClassOf(:K ObjectSomeValuesFrom(:r :S))
SubClassOf(:S ObjectSomeValuesFrom(ObjectInverseOf(:s) ObjectOneOf(:u)))
SubClassOf(:M ObjectAllValuesFrom(:s :Z))
SubClassOf(:Z ObjectOneOf(:u :v))
SubClassOf(:W ObjectAllValuesFrom(:p :B))
ClassAssertion(ObjectSomeValuesFrom(:p :D) :u)
DisjointClasses(:B :D)
ClassAssertion(:Cq :u)
ClassAssertion(:Cq :v)
SubClassOf(ObjectSomeValuesFrom(:r :Cq) :Ans)
SubClassOf(:K ObjectSomeValuesFrom(:t ObjectIntersectionOf(ObjectOneOf(:u) ObjectUnionOf(:M :N))))
SubClassOf(:N ObjectAllValuesFrom(ObjectInverseOf(:t) :Ans))
SameIndividual(:u :v)
)";

#[derive(Clone, Copy)]
pub(super) struct ContainFixture {
    pub name: &'static str,
    pub prefix: &'static str,
    pub src: &'static str,
    pub unsat: &'static [&'static str],
    pub top: &'static [&'static str],
    pub subs: &'static [(&'static str, &'static str)],
}

pub(super) const FIXTURE_Z1N: ContainFixture = ContainFixture {
    name: "z1n",
    prefix: "http://example.org/pf3#",
    src: Z1N,
    unsat: &[],
    top: &[],
    subs: &[],
};

pub(super) const FIXTURE_R1_MEET: ContainFixture = ContainFixture {
    name: "r1_meet",
    prefix: "http://example.org/r1m#",
    src: R1_MEET,
    unsat: &[],
    top: &[],
    subs: &[("K", "Ans")],
};

pub(super) const FIXTURE_R1_H41F: ContainFixture = ContainFixture {
    name: "r1_h41f",
    prefix: "http://example.org/r1f#",
    src: R1_H41F,
    unsat: &[],
    top: &[],
    subs: &[("K", "Ans"), ("Z", "W")],
};

pub(super) const FIXTURE_S5B_S5E: ContainFixture = ContainFixture {
    name: "s5b_s5e",
    prefix: "http://example.org/s5e#",
    src: S5B_S5E,
    unsat: &[],
    top: &[],
    subs: &[("K", "Ans"), ("Z", "Cq")],
};

pub(super) fn declared_classes(ax: &[Axiom]) -> Vec<Class> {
    let mut out: BTreeSet<Class> = BTreeSet::new();
    for a in ax {
        if let AxiomKind::Declaration(Entity::Class(c)) = &a.kind {
            out.insert(c.clone());
        }
    }
    let mut classes: Vec<Class> = out.into_iter().collect();
    classes.push(Class::thing());
    classes.push(Class::nothing());
    classes
}

pub(super) fn signature_classes(ax: &[Axiom]) -> Vec<Class> {
    let mut out: BTreeSet<Class> = BTreeSet::new();
    for a in ax {
        for entity in a.signature() {
            if let Entity::Class(c) = entity {
                out.insert(c);
            }
        }
    }
    out.insert(Class::thing());
    out.insert(Class::nothing());
    out.into_iter().collect()
}

pub(super) fn pairs(tax: &Taxonomy, classes: &[Class]) -> BTreeSet<(Class, Class)> {
    let mut out = BTreeSet::new();
    for a in classes {
        for b in classes {
            if tax.is_subclass(a, b) {
                out.insert((a.clone(), b.clone()));
            }
        }
    }
    out
}

/// Builds the exact expected `(Class, Class)` subsumption matrix from a HermiT oracle
/// specification (`unsat`, `top`, and explicit named `subs`).
pub(super) fn oracle_pairs(f: &ContainFixture, classes: &[Class]) -> BTreeSet<(Class, Class)> {
    let cls = |s: &str| Class::new(format!("{}{s}", f.prefix));
    let unsat: BTreeSet<Class> = f.unsat.iter().map(|s| cls(s)).collect();
    let top: BTreeSet<Class> = f.top.iter().map(|s| cls(s)).collect();
    let mut out = BTreeSet::new();
    for a in classes {
        out.insert((a.clone(), a.clone()));
        out.insert((a.clone(), Class::thing()));
        out.insert((Class::nothing(), a.clone()));
        if unsat.contains(a) {
            for b in classes {
                out.insert((a.clone(), b.clone()));
            }
        }
        if top.contains(a) {
            for b in classes {
                out.insert((b.clone(), a.clone()));
            }
        }
    }
    for &(a, b) in f.subs {
        out.insert((cls(a), cls(b)));
    }
    out
}

#[derive(Clone, Copy)]
pub(super) struct ContainRun {
    pub threads: usize,
    pub expansion: Expansion,
    pub dl_steps: bool,
    pub marker_mode: u8,
    pub repair: bool,
    pub check_rooted_over: bool,
    pub always_check_deficits: bool,
}

pub(super) fn assert_contain_run(
    at: &str,
    ax: &[Axiom],
    classes: &[Class],
    want: &BTreeSet<(Class, Class)>,
    run: ContainRun,
    mismatch_label: &str,
) {
    marker_test_mode(run.marker_mode, true);
    let mut k = Classifier::of(ax);
    let out = k
        .classify(&Limits {
            threads: run.threads,
            expansion: run.expansion,
            rooted: true,
            rooted_decline: false,
            rooted_marker_repair: run.repair,
            dl_steps: run.dl_steps,
            ..Limits::default()
        })
        .unwrap();
    marker_test_mode(0, false);

    assert_eq!(out.stats.tier, Tier::Disjunctive, "{at}");
    assert_eq!(
        out.consistency,
        Consistency::Consistent,
        "{at}: expected consistent"
    );
    assert!(
        out.complete
            && !out.stats.dl_over_budget
            && (!run.check_rooted_over || !out.stats.dl_rooted_over),
        "{at}: incomplete or over budget (complete={}, over={}, rooted_over={}, work={}, stored={}, peak_memory={})",
        out.complete,
        out.stats.dl_over_budget,
        out.stats.dl_rooted_over,
        out.stats.dl_work,
        out.stats.dl_stored,
        out.stats.peak_memory
    );
    if run.repair || run.always_check_deficits {
        assert_eq!(
            out.stats.dl_marker_deficits,
            [0, 0, 0],
            "{at}: non-zero marker deficits"
        );
    }
    assert_eq!(
        pairs(&out.taxonomy, classes),
        *want,
        "{at}: {mismatch_label}"
    );
}
