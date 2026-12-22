//! The states of the automata that a run of the Horn rules defers once the rules passed
//! their memory budget (F24, "Deferred states of the Horn rules"). Each ontology is
//! classified with the states deferred in every run and in none, which must give the
//! same taxonomy and the same types of the individuals, and the answers that a fixture is
//! written for are checked by name.

use super::horn::{DeferStates, with_defer_states};
use super::{Classification, Classifier, Limits, Realization};
use crate::model::*;
use crate::ofn_read;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

fn doc(body: &str) -> Vec<Axiom> {
    ofn_read::parse(&format!(
        "Prefix(:=<http://ex.org/>)\nPrefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
    ))
    .unwrap()
    .axioms
}

fn ex(n: &str) -> Class {
    Class::new(format!("http://ex.org/{n}"))
}

/// What a classification in `mode` answers: the classification, the types of the
/// individuals and the states the run's index defers.
fn run(
    axioms: &[Axiom],
    limits: &Limits,
    mode: DeferStates,
) -> (Classification, Option<Realization>, usize) {
    let mut k = Classifier::of(axioms);
    let out = with_defer_states(mode, || k.classify(limits)).unwrap();
    let states = k
        .sat
        .index
        .as_ref()
        .and_then(|ix| ix.horn.as_ref())
        .and_then(|h| h.defer.as_ref())
        .map_or(0, |d| d.states());
    (out, k.realization(), states)
}

/// Classifies with the states deferred and without, on one and four threads, and gives
/// the answers of the deferring run on one thread with the states its index defers.
fn same_answers(name: &str, axioms: &[Axiom], limits: &Limits) -> (Classification, usize) {
    let mut first = None;
    for threads in [1, 4] {
        let limits = Limits {
            threads,
            ..limits.clone()
        };
        let (eager, eager_types, none) = run(axioms, &limits, DeferStates::Never);
        let (lazy, lazy_types, states) = run(axioms, &limits, DeferStates::Always);
        assert_eq!(
            none, 0,
            "{name}: a run that defers no state builds no table"
        );
        assert_eq!(
            eager.consistent, lazy.consistent,
            "{name} on {threads} threads: the consistency"
        );
        assert!(
            eager.taxonomy == lazy.taxonomy,
            "{name} on {threads} threads: the taxonomies"
        );
        assert_eq!(
            eager_types, lazy_types,
            "{name} on {threads} threads: the types of the individuals"
        );
        assert_eq!(
            eager.complete, lazy.complete,
            "{name} on {threads} threads: the completeness"
        );
        assert!(
            !lazy.stats.horn_deferred && !lazy.stats.horn_over_budget,
            "{name}: a run that defers from the start reports no budget"
        );
        first.get_or_insert((lazy, states));
    }
    first.expect("two runs")
}

/// The fixtures, the subsumptions each is written for, and whether its index defers a
/// state.
struct Case {
    name: &'static str,
    body: &'static str,
    want: &'static [(&'static str, &'static str)],
    defers: bool,
}

const CASES: &[Case] = &[
    // a part of a whole is part of what the whole is: the successor by the inverse
    // property needs the state of the whole, since a conjunction reads it there
    Case {
        name: "part-of-the-whole",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Tcell :Cell)
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
EquivalentClasses(:TcellNucleus ObjectIntersectionOf(:Nucleus ObjectSomeValuesFrom(:po :Tcell)))
EquivalentClasses(:CellNucleus ObjectIntersectionOf(:Nucleus ObjectSomeValuesFrom(:po :Cell)))
EquivalentClasses(:HasTcellNucleus ObjectSomeValuesFrom(:hp :TcellNucleus))
EquivalentClasses(:HasCellNucleus ObjectSomeValuesFrom(:hp :CellNucleus))",
        want: &[
            ("Tcell", "HasTcellNucleus"),
            ("Tcell", "HasCellNucleus"),
            ("TcellNucleus", "CellNucleus"),
        ],
        defers: true,
    },
    // the state passes a successor that does not need it to one that does
    Case {
        name: "through-a-part",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
SubClassOf(:Nucleus ObjectSomeValuesFrom(:hp :Nucleolus))
SubClassOf(:Nucleolus ObjectSomeValuesFrom(:hp :Core))
EquivalentClasses(:TcellCore ObjectIntersectionOf(:Core ObjectSomeValuesFrom(:po :Tcell)))
EquivalentClasses(:HasTcellCore ObjectSomeValuesFrom(:hp :TcellCore))
EquivalentClasses(:Unused ObjectIntersectionOf(:Other ObjectSomeValuesFrom(:po :Tcell)))",
        want: &[("Tcell", "HasTcellCore")],
        defers: true,
    },
    // a symmetric transitive property: the context of a class with a link holds the
    // restriction over itself, and its successor reads the classes of the context
    Case {
        name: "symmetric-transitive",
        body: "SymmetricObjectProperty(:p)
TransitiveObjectProperty(:p)
SubClassOf(:A ObjectSomeValuesFrom(:p :B))
SubClassOf(:A :Z)
SubClassOf(:B ObjectSomeValuesFrom(:p :C))
EquivalentClasses(:X ObjectIntersectionOf(:C ObjectSomeValuesFrom(:p :Z)))
EquivalentClasses(:W ObjectSomeValuesFrom(:p :X))
EquivalentClasses(:V ObjectSomeValuesFrom(:p :Z))
EquivalentClasses(:U ObjectIntersectionOf(:Z ObjectSomeValuesFrom(:p :C)))",
        want: &[("A", "W"), ("A", "V"), ("A", "U")],
        defers: true,
    },
    // a chain into the restriction's property gives the state loops by two properties
    Case {
        name: "chain-into-the-property",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
InverseObjectProperties(:from :into)
SubObjectPropertyOf(ObjectPropertyChain(:po :tax) :tax)
SubObjectPropertyOf(ObjectPropertyChain(:from :tax) :tax)
SubClassOf(:Org ObjectSomeValuesFrom(:tax :Human))
SubClassOf(:Org ObjectSomeValuesFrom(:hp :Part))
SubClassOf(:Part ObjectSomeValuesFrom(:into :Later))
EquivalentClasses(:HumanPart ObjectIntersectionOf(:Part ObjectSomeValuesFrom(:tax :Human)))
EquivalentClasses(:HumanLater ObjectIntersectionOf(:Later ObjectSomeValuesFrom(:tax :Human)))
EquivalentClasses(:W ObjectSomeValuesFrom(:hp :HumanPart))
EquivalentClasses(:V ObjectSomeValuesFrom(:into :HumanLater))
EquivalentClasses(:T ObjectSomeValuesFrom(:hp :V))",
        want: &[("Org", "W"), ("Org", "T")],
        defers: true,
    },
    // the successor is unsatisfiable only as a part of the whole
    Case {
        name: "unsatisfiable-part",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Whole ObjectSomeValuesFrom(:hp :Part))
SubClassOf(:Whole :Marked)
SubClassOf(ObjectIntersectionOf(:Part ObjectSomeValuesFrom(:po :Marked)) owl:Nothing)
SubClassOf(:Other ObjectSomeValuesFrom(:hp :Part))",
        want: &[("Whole", "http://www.w3.org/2002/07/owl#Nothing")],
        defers: true,
    },
    // an individual of the whole: its context stands for an element and takes every state
    Case {
        name: "an-individual-of-the-whole",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
EquivalentClasses(:TcellNucleus ObjectIntersectionOf(:Nucleus ObjectSomeValuesFrom(:po :Tcell)))
EquivalentClasses(:HasTcellNucleus ObjectSomeValuesFrom(:hp :TcellNucleus))
ClassAssertion(:Tcell :t)
ClassAssertion(:Nucleus :n)
ObjectPropertyAssertion(:hp :t :n)
EquivalentClasses(:PartOfT ObjectSomeValuesFrom(:po ObjectOneOf(:t)))",
        want: &[("Tcell", "HasTcellNucleus")],
        defers: true,
    },
    // a functional property under the inverse: its links carry every state, since the
    // at-most rules read the conjunctions of the successors they count
    Case {
        name: "a-functional-part",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubObjectPropertyOf(:core :hp)
FunctionalObjectProperty(:core)
SubClassOf(:Tcell ObjectSomeValuesFrom(:core :Nucleus))
SubClassOf(:Tcell ObjectSomeValuesFrom(:core :Dense))
EquivalentClasses(:TcellNucleus ObjectIntersectionOf(:Nucleus ObjectSomeValuesFrom(:po :Tcell)))
EquivalentClasses(:DenseNucleus ObjectIntersectionOf(:Nucleus :Dense))
EquivalentClasses(:W ObjectSomeValuesFrom(:hp ObjectIntersectionOf(:TcellNucleus :DenseNucleus)))",
        want: &[("Tcell", "W")],
        defers: true,
    },
    // a restriction with a told subsumer that triggers an existential rule (`exist_of`):
    // deferred via `link_exist` / `succ_exist` / `loop_exist` / `back_exist`
    Case {
        name: "a-told-subsumer",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
SubClassOf(ObjectSomeValuesFrom(:po :Tcell) :InTcell)
EquivalentClasses(:W ObjectSomeValuesFrom(:hp :InTcell))",
        want: &[("Tcell", "W")],
        defers: true,
    },
    // `exist_of` triggered through a property chain composing into the existential role
    Case {
        name: "exist-of-through-role-composition",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubObjectPropertyOf(ObjectPropertyChain(:lead :hp) :reach)
SubClassOf(:Outer ObjectSomeValuesFrom(:lead :Tcell))
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
SubClassOf(ObjectSomeValuesFrom(:po :Tcell) :InTcell)
EquivalentClasses(:W ObjectSomeValuesFrom(:reach :InTcell))",
        want: &[("Outer", "W")],
        defers: true,
    },
    // `exist_of` triggered by a loop on a context holding a deferred state
    Case {
        name: "exist-of-through-loop",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
SubClassOf(:Nucleus ObjectHasSelf(:inheres))
SubClassOf(ObjectSomeValuesFrom(:po :Tcell) :InTcell)
EquivalentClasses(:W ObjectSomeValuesFrom(:inheres :InTcell))
EquivalentClasses(:Hit ObjectSomeValuesFrom(:hp :W))",
        want: &[("Tcell", "Hit")],
        defers: true,
    },
    // `exist_of` on an unrelated role (`:inheres`) triggered when a context receives the
    // deferred state via a zig bounce back along `:po`
    Case {
        name: "exist-of-through-zig-bounce",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubObjectPropertyOf(ObjectPropertyChain(:hp :po) :ov)
SubObjectPropertyOf(ObjectPropertyChain(:ov :po) :ov)
SubClassOf(:Q ObjectSomeValuesFrom(:inheres :P))
SubClassOf(:P :Z)
SubClassOf(:P ObjectSomeValuesFrom(:hp :A))
SubClassOf(:A ObjectSomeValuesFrom(:hp :B))
SubClassOf(ObjectSomeValuesFrom(:ov :Z) :OvZ)
EquivalentClasses(:Hit ObjectSomeValuesFrom(:inheres :OvZ))",
        want: &[("Q", "Hit")],
        defers: true,
    },
    // a told subsumer of the restriction whose only use is a conjunction: the profile
    // watches the conjunction's other operand
    Case {
        name: "a-told-subsumer-in-a-conjunction",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
EquivalentClasses(:InTcell ObjectSomeValuesFrom(:po :Tcell))
EquivalentClasses(:TcellNucleus ObjectIntersectionOf(:Nucleus :InTcell))
EquivalentClasses(:W ObjectSomeValuesFrom(:hp :TcellNucleus))",
        want: &[("Tcell", "W")],
        defers: true,
    },
    // a conjunction of two restrictions: both defer their states via reachability tokens
    Case {
        name: "two-restrictions-in-a-conjunction",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Organ ObjectSomeValuesFrom(:hp :Tcell))
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
EquivalentClasses(:Both ObjectIntersectionOf(ObjectSomeValuesFrom(:po :Tcell) ObjectSomeValuesFrom(:po :Organ)))
EquivalentClasses(:W ObjectSomeValuesFrom(:hp ObjectSomeValuesFrom(:hp :Both)))",
        want: &[("Organ", "W")],
        defers: true,
    },
    // two disjoint restrictions: both defer their states via reachability tokens
    Case {
        name: "two-disjoint-restrictions",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Organ ObjectSomeValuesFrom(:hp :Tcell))
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
DisjointClasses(ObjectSomeValuesFrom(:po :Tcell) ObjectSomeValuesFrom(:po :Organ))",
        want: &[("Organ", "http://www.w3.org/2002/07/owl#Nothing")],
        defers: true,
    },
    // three-way nested conjunction of deferred restrictions
    Case {
        name: "three-restrictions-in-a-nested-conjunction",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Body ObjectSomeValuesFrom(:hp :Organ))
SubClassOf(:Organ ObjectSomeValuesFrom(:hp :Tcell))
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
EquivalentClasses(:All3 ObjectIntersectionOf(ObjectSomeValuesFrom(:po :Body) ObjectSomeValuesFrom(:po :Organ) ObjectSomeValuesFrom(:po :Tcell)))
EquivalentClasses(:W ObjectSomeValuesFrom(:hp ObjectSomeValuesFrom(:hp ObjectSomeValuesFrom(:hp :All3))))",
        want: &[("Body", "W")],
        defers: true,
    },
    // bidirectional need flow across a zig bounce: a state crosses a link and returns
    // along its inverse as another state back to an ancestor holding the watched partner
    Case {
        name: "zig-bounce-bidirectional-need",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubObjectPropertyOf(ObjectPropertyChain(:hp :po) :ov)
SubObjectPropertyOf(ObjectPropertyChain(:ov :po) :ov)
SubClassOf(:P :W)
SubClassOf(:P :Z)
SubClassOf(:P ObjectSomeValuesFrom(:hp :A))
SubClassOf(:A ObjectSomeValuesFrom(:hp :B))
EquivalentClasses(:Hit ObjectIntersectionOf(:W ObjectSomeValuesFrom(:ov :Z)))",
        want: &[("P", "Hit")],
        defers: true,
    },
    // a loop on a context whose profile needs a deferred state
    Case {
        name: "loop-with-deferred-state",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:A ObjectHasSelf(:po))
SubClassOf(:A ObjectSomeValuesFrom(:hp :B))
SubClassOf(:A :Tcell)
SubClassOf(:A :W)
EquivalentClasses(:Hit ObjectIntersectionOf(:W ObjectSomeValuesFrom(:po :Tcell)))",
        want: &[("A", "Hit")],
        defers: true,
    },
    // a restriction disjoint with a class: every member of the set publishes the token
    Case {
        name: "a-restriction-in-a-disjointness",
        body: "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :Nucleus))
SubClassOf(:Nucleus :Plant)
SubClassOf(:Cell ObjectSomeValuesFrom(:hp :Other))
DisjointClasses(:Plant ObjectSomeValuesFrom(:po :Tcell))",
        want: &[("Tcell", "http://www.w3.org/2002/07/owl#Nothing")],
        defers: true,
    },
];

#[test]
fn the_fixtures_answer_the_same_with_the_states_deferred() {
    for case in CASES {
        let axioms = doc(case.body);
        let (out, states) = same_answers(case.name, &axioms, &Limits::default());
        assert_eq!(
            states > 0,
            case.defers,
            "{}: {states} deferred states",
            case.name
        );
        for (a, b) in case.want {
            let sup = if b.starts_with("http") {
                Class::new(b.to_string())
            } else {
                ex(b)
            };
            assert!(
                out.taxonomy.is_subclass(&ex(a), &sup),
                "{}: {a} ⊑ {b}",
                case.name
            );
        }
    }
}

/// The repros of the first review of the deferred states, each with the subsumption the
/// eager rules derive and an earlier deferring run missed.
const REPROS: &[(&str, &str, &str, &str)] = &[
    // a context that is its own successor hears of its own new profile and extends the
    // link to itself again
    (
        "a-link-to-itself",
        "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
InverseObjectProperties(:s :sinv)
SubClassOf(:A ObjectSomeValuesFrom(:hp :A))
SubClassOf(:A :Tcell)
SubClassOf(:A ObjectSomeValuesFrom(:s :Trigger))
SubClassOf(:Trigger ObjectAllValuesFrom(:sinv :W))
EquivalentClasses(:Goal ObjectIntersectionOf(:W ObjectSomeValuesFrom(:po :Tcell)))
EquivalentClasses(:HasGoal ObjectSomeValuesFrom(:hp :Goal))",
        "A",
        "HasGoal",
    ),
    // `Z ⊑ ∀s.(∃r.Z)` with `s` no inverse of a role under `r` gives a new successor,
    // which no deferred state stands for
    (
        "a-universal-on-the-node-by-another-role",
        "SubClassOf(:Z ObjectAllValuesFrom(:s ObjectSomeValuesFrom(:r :Z)))
SubClassOf(:Z ObjectSomeValuesFrom(:s :B))
SubClassOf(:B ObjectAllValuesFrom(:r :Bad))
SubClassOf(ObjectIntersectionOf(:Z :Bad) owl:Nothing)
EquivalentClasses(:Unused ObjectIntersectionOf(:Other ObjectSomeValuesFrom(:r :Z)))",
        "Z",
        "http://www.w3.org/2002/07/owl#Nothing",
    ),
    // a world wakes a lazy individual of the global state whose successor it changes
    (
        "a-world-wakes-a-lazy-individual",
        "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
InverseObjectProperties(:r :rinv)
ClassAssertion(:Tcell :a)
ClassAssertion(owl:Thing :o)
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :B))
SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
SubClassOf(:C ObjectOneOf(:o))
SubClassOf(:C ObjectAllValuesFrom(:rinv :Part))
SubClassOf(ObjectIntersectionOf(:Part ObjectSomeValuesFrom(:po :Tcell)) owl:Nothing)",
        "C",
        "http://www.w3.org/2002/07/owl#Nothing",
    ),
    // the lazy individual is two links above the context the world changes, and the
    // context between them never held the state
    (
        "a-world-wakes-a-lazy-individual-two-links-up",
        "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
InverseObjectProperties(:r :rinv)
ClassAssertion(:Tcell :a)
ClassAssertion(owl:Thing :o)
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :B))
SubClassOf(:B ObjectSomeValuesFrom(:hp :B2))
SubClassOf(:B2 ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
SubClassOf(:C ObjectOneOf(:o))
SubClassOf(:C ObjectAllValuesFrom(:rinv :Part))
SubClassOf(ObjectIntersectionOf(:Part ObjectSomeValuesFrom(:po :Tcell)) owl:Nothing)",
        "C",
        "http://www.w3.org/2002/07/owl#Nothing",
    ),
    // a world wakes a lazy context that became real in this world rather than globally,
    // without poisoning defer_seen before it becomes real
    (
        "a-world-wakes-a-world-real-lazy-context",
        "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
InverseObjectProperties(:r :rinv)
ClassAssertion(owl:Thing :o)
SubClassOf(:C :Tcell)
SubClassOf(:C ObjectSomeValuesFrom(:hp :B))
SubClassOf(:B ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
SubClassOf(:C ObjectSomeValuesFrom(:k ObjectOneOf(:o)))
SubClassOf(:C ObjectAllValuesFrom(:k :GivePart))
SubClassOf(:GivePart ObjectAllValuesFrom(:rinv :Part))
SubClassOf(ObjectIntersectionOf(:Part ObjectSomeValuesFrom(:po :Tcell)) owl:Nothing)",
        "C",
        "http://www.w3.org/2002/07/owl#Nothing",
    ),
    // the backward wake walk crosses a link whose subrole is under an at-most
    // restriction (reads(r) is true even though carries(r) is false)
    (
        "a-world-wake-crosses-an-at-most-subrole",
        "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
InverseObjectProperties(:r :rinv)
SubObjectPropertyOf(:hp_func :hp)
SubClassOf(:Unrelated ObjectMaxCardinality(1 :hp_func :OtherClass))
ClassAssertion(:Tcell :a)
ClassAssertion(owl:Thing :o)
SubClassOf(:Tcell ObjectSomeValuesFrom(:hp :B))
SubClassOf(:B ObjectSomeValuesFrom(:hp_func :B2))
SubClassOf(:B2 ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
SubClassOf(:C ObjectOneOf(:o))
SubClassOf(:C ObjectAllValuesFrom(:rinv :Part))
SubClassOf(ObjectIntersectionOf(:Part ObjectSomeValuesFrom(:po :Tcell)) owl:Nothing)",
        "C",
        "http://www.w3.org/2002/07/owl#Nothing",
    ),
    // a world copies a predecessor X that links to a lazy successor P; the bidirectional
    // wake walk crosses X --r--> P to wake P so a bounced state returns to X via R4
    (
        "a-world-wake-crosses-forward-link-for-r4-return",
        "TransitiveObjectProperty(:po)
InverseObjectProperties(:po :hp)
SubObjectPropertyOf(ObjectPropertyChain(:hp :po) :ov)
SubObjectPropertyOf(ObjectPropertyChain(:ov :po) :ov)
InverseObjectProperties(:r :rinv)
ClassAssertion(:X :x)
ClassAssertion(owl:Thing :o)
SubClassOf(:X ObjectSomeValuesFrom(:hp :P))
SubClassOf(:P :Z)
SubClassOf(:P ObjectSomeValuesFrom(:hp :A))
SubClassOf(:X ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
SubClassOf(:C ObjectOneOf(:o))
SubClassOf(:C ObjectAllValuesFrom(:rinv :W))
SubClassOf(ObjectIntersectionOf(:W ObjectSomeValuesFrom(:ov :Z)) owl:Nothing)",
        "C",
        "http://www.w3.org/2002/07/owl#Nothing",
    ),
];

#[test]
fn the_review_repros_answer_the_same_with_the_states_deferred() {
    for &(name, body, a, b) in REPROS {
        let axioms = doc(body);
        let (out, _) = same_answers(name, &axioms, &Limits::default());
        let sup = if b.starts_with("http") {
            Class::new(b.to_string())
        } else {
            ex(b)
        };
        assert!(out.taxonomy.is_subclass(&ex(a), &sup), "{name}: {a} ⊑ {b}");
    }
}

/// A world copies `:Y` before non-lazy intermediate `:X` becomes world-real (so the
/// initial wake walk skips `:X` without poisoning `defer_seen`). Once `:Y` makes `:X`
/// real without copying `:X`, `World::make_real` must still walk `deferring_sources`
/// from `:X` across `reads_pred` (`:X --hp--> :P`) to wake globally-real lazy `:P`.
#[test]
fn make_real_wakes_lazy_successor_through_non_lazy_intermediate() {
    let axioms = doc("InverseObjectProperties(:po :hp)
InverseObjectProperties(:a :ainv)
InverseObjectProperties(:b :binv)
SubObjectPropertyOf(ObjectPropertyChain(:a :b) :ab)
SubObjectPropertyOf(ObjectPropertyChain(:binv :ainv) :bainv)
SubObjectPropertyOf(ObjectPropertyChain(:ab :bainv) :bounce)
SubObjectPropertyOf(ObjectPropertyChain(:hp :bounce) :mid)
SubObjectPropertyOf(ObjectPropertyChain(:po :mid) :ov)
InverseObjectProperties(:r :rinv)
ClassAssertion(:SeedY :y)
SubClassOf(:SeedY ObjectSomeValuesFrom(:u :Y))
ClassAssertion(:SeedP :p)
SubClassOf(:SeedP ObjectSomeValuesFrom(:u :P))
ClassAssertion(owl:Thing :o)
SubClassOf(:P :Z)
SubClassOf(:P ObjectSomeValuesFrom(:a :A))
SubClassOf(:A ObjectSomeValuesFrom(:b :B))
SubClassOf(:X ObjectSomeValuesFrom(:hp :P))
SubClassOf(:X ObjectSomeValuesFrom(:hp :Y))
SubClassOf(:Y ObjectSomeValuesFrom(:r ObjectOneOf(:o)))
SubClassOf(:C ObjectOneOf(:o))
SubClassOf(:C ObjectAllValuesFrom(:rinv :W))
SubClassOf(:W ObjectSomeValuesFrom(:m2 :D))
SubClassOf(:D ObjectSomeValuesFrom(:m :X))
SubClassOf(ObjectIntersectionOf(:W ObjectSomeValuesFrom(:ov :Z)) owl:Nothing)");
    let (out, states) = same_answers(
        "make-real-non-lazy-intermediate",
        &axioms,
        &Limits::default(),
    );
    assert!(states > 0, "expected deferred states");
    assert!(
        out.taxonomy.is_subclass(
            &ex("C"),
            &Class::new("http://www.w3.org/2002/07/owl#Nothing".to_string())
        ),
        "C ⊑ owl:Nothing"
    );
}

#[test]
fn defer_scratch_accounts_for_role_hierarchy_edges() {
    use super::horn::defer_scratch;
    use super::index::{Role, Roles};
    let empty = Roles {
        sup: vec![Vec::new(); 64],
        ..Roles::default()
    };
    let base = defer_scratch(128, &empty);

    let mut dense = empty;
    for r in 0..64 as Role {
        dense.sup[r as usize] = (r..64 as Role).collect();
    }
    dense.comp.insert((0, 1), (0..32 as Role).collect());
    let expected_edges: usize = dense.sup.iter().map(Vec::len).sum::<usize>() + 32;
    let grown = defer_scratch(128, &dense);
    assert_eq!(
        grown - base,
        expected_edges * 2 * std::mem::size_of::<Role>(),
        "defer_scratch must account for sub_of and comp_into edge buffers"
    );
}

/// A family whose conjunctions grow with the product of its wholes and its parts when
/// every state goes to every successor: each of `wholes` classes is part of a chain of
/// its own and has the same `parts` parts, and only the first part reads a state.
fn family(wholes: usize, parts: usize, depth: usize) -> String {
    use std::fmt::Write;
    let mut body = String::from(
        "TransitiveObjectProperty(:po)\nInverseObjectProperties(:po :hp)\n\
         EquivalentClasses(:Marked ObjectIntersectionOf(:P0 ObjectSomeValuesFrom(:po :Root)))\n\
         EquivalentClasses(:HasMarked ObjectSomeValuesFrom(:hp :Marked))\n",
    );
    for p in 0..parts {
        writeln!(body, "SubClassOf(:P{p} :Part)").unwrap();
        if p + 1 < parts {
            writeln!(
                body,
                "SubClassOf(:P{p} ObjectSomeValuesFrom(:hp :P{}))",
                p + 1
            )
            .unwrap();
        }
    }
    for w in 0..wholes {
        writeln!(body, "SubClassOf(:W{w} ObjectSomeValuesFrom(:hp :P0))").unwrap();
        writeln!(body, "SubClassOf(:W{w} ObjectSomeValuesFrom(:po :W{w}L0))").unwrap();
        for d in 0..depth {
            // each level of the chain is the filler of a negative restriction of its own
            writeln!(
                body,
                "EquivalentClasses(:In{w}L{d} ObjectIntersectionOf(:Never ObjectSomeValuesFrom(:po :W{w}L{d})))"
            )
            .unwrap();
            if d + 1 < depth {
                writeln!(
                    body,
                    "SubClassOf(:W{w}L{d} ObjectSomeValuesFrom(:po :W{w}L{}))",
                    d + 1
                )
                .unwrap();
            } else {
                writeln!(
                    body,
                    "SubClassOf(:W{w}L{d} ObjectSomeValuesFrom(:po :Root))"
                )
                .unwrap();
            }
        }
    }
    body
}

#[test]
fn deferred_states_make_fewer_conjunctions() {
    let axioms = doc(&family(24, 6, 6));
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let (eager, _, _) = run(&axioms, &limits, DeferStates::Never);
    let (lazy, _, states) = run(&axioms, &limits, DeferStates::Always);
    assert!(states > 0);
    assert!(eager.taxonomy == lazy.taxonomy);
    for w in 0..24 {
        assert!(
            lazy.taxonomy
                .is_subclass(&ex(&format!("W{w}")), &ex("HasMarked"))
        );
    }
    // every whole gives each part a conjunction of its own when the states are not
    // deferred, and the wholes share one conjunction of the part that reads a state
    assert!(
        eager.stats.conjunctions >= 24 * 6,
        "{} conjunctions without deferring",
        eager.stats.conjunctions
    );
    assert!(
        lazy.stats.conjunctions * 8 <= eager.stats.conjunctions,
        "{} conjunctions against {}",
        lazy.stats.conjunctions,
        eager.stats.conjunctions
    );
    assert!(lazy.stats.peak_memory < eager.stats.peak_memory);
}

/// A run whose Horn rules pass the caller's memory limit classifies again with the
/// states deferred, takes every axiom and says so, where a run that defers none falls
/// back to the EL rules and leaves the axioms outside OWL 2 EL out.
#[test]
fn a_run_past_its_budget_classifies_again_with_the_states_deferred() {
    let axioms = doc(&family(48, 8, 8));
    for threads in [1, 4] {
        let free = Limits {
            threads,
            ..Limits::default()
        };
        let (eager, _, _) = run(&axioms, &free, DeferStates::Never);
        let (lazy, _, _) = run(&axioms, &free, DeferStates::Always);
        assert!(
            lazy.stats.peak_memory * 2 < eager.stats.peak_memory,
            "{} bytes against {}",
            lazy.stats.peak_memory,
            eager.stats.peak_memory
        );
        let capped = Limits {
            max_memory: Some(lazy.stats.peak_memory / 2 + eager.stats.peak_memory / 2),
            ..free.clone()
        };
        let mut k = Classifier::of(&axioms);
        let out = k.classify(&capped).unwrap();
        assert!(out.stats.horn_deferred && !out.stats.horn_over_budget);
        assert!(out.complete && k.excluded().is_empty());
        assert!(out.taxonomy == eager.taxonomy);
        // the next run starts again and takes the same path
        let again = k.classify(&capped).unwrap();
        assert!(again.taxonomy == eager.taxonomy);
        let mut k = Classifier::of(&axioms);
        let fell = with_defer_states(DeferStates::Never, || k.classify(&capped)).unwrap();
        assert!(fell.stats.horn_over_budget && !fell.stats.horn_deferred);
        assert!(!fell.complete && !k.excluded().is_empty());
    }
}

#[test]
fn an_unsuccessful_bound_rebuilds_a_deferred_horn_fallback() {
    let axioms = doc(&format!(
        "{} SubClassOf(:P ObjectUnionOf(:Q :R))
        SubClassOf(ObjectIntersectionOf(:P :Q) :S)
        SubClassOf(ObjectIntersectionOf(:P :R) :S)
        SubClassOf(:S ObjectHasValue(:next :a))
        ClassAssertion(:W0 :a)",
        family(48, 8, 8)
    ));
    let limits = Limits {
        threads: 1,
        dl_work: Some(1),
        dl_attempt_work: Some(1),
        ..Limits::default()
    };
    let (lazy, _, _) = run(&axioms, &limits, DeferStates::Always);
    let limits = Limits {
        max_memory: Some(lazy.stats.peak_memory + lazy.stats.peak_memory / 8),
        ..limits
    };
    let mut kept = Classifier::of(&axioms);
    let expected = kept.classify(&limits).unwrap();
    assert!(expected.consistent && !expected.complete);
    assert!(expected.stats.horn_deferred && expected.stats.dl_over_budget);
    assert!(!kept.excluded().is_empty());
    assert!(kept.realization().is_some());

    let mut rebuilt = Classifier::of(&axioms);
    let shed = std::rc::Rc::new(std::cell::Cell::new(false));
    let observed = shed.clone();
    let actual = super::admission_test::with_point_hook(
        move |point| {
            if point == super::admission_test::Point::BoundsFallbackShed {
                observed.set(true);
            }
        },
        || {
            rebuilt.classify(&Limits {
                bounds: true,
                ..limits
            })
        },
    );
    assert!(shed.get(), "the bounds must shed the fallback");
    let actual = actual.unwrap();
    assert!(!actual.stats.bounds_certified && actual.stats.horn_deferred);
    assert_eq!(actual.consistency, expected.consistency);
    assert_eq!(actual.complete, expected.complete);
    assert!(actual.taxonomy == expected.taxonomy);
    assert_eq!(rebuilt.excluded(), kept.excluded());
    assert_eq!(rebuilt.realization(), kept.realization());
}

/// An ontology without a state to defer keeps its fallback: the run that starts again
/// finds none and the EL rules answer, as before.
#[test]
fn a_run_without_states_to_defer_falls_back_as_before() {
    let axioms = doc("InverseObjectProperties(:r :s)
SubClassOf(:A ObjectSomeValuesFrom(:r :B))
SubClassOf(:B ObjectAllValuesFrom(:s :C))
SubClassOf(:A ObjectSomeValuesFrom(:r :D))
SubClassOf(:D ObjectAllValuesFrom(:s :E))");
    let free = Limits {
        threads: 1,
        ..Limits::default()
    };
    let (eager, _, states) = run(&axioms, &free, DeferStates::Always);
    assert_eq!(states, 0);
    assert!(eager.taxonomy.is_subclass(&ex("A"), &ex("C")));
    let mut cap = eager.stats.peak_memory;
    // the largest limit that the Horn rules pass and the EL rules fit, when there is one
    let mut fell = None;
    while cap > 1024 {
        cap -= cap / 16;
        let limits = Limits {
            max_memory: Some(cap),
            ..free.clone()
        };
        let mut k = Classifier::of(&axioms);
        match k.classify(&limits) {
            Ok(out) if out.stats.horn_over_budget => {
                fell = Some(out);
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    if let Some(out) = fell {
        assert!(!out.stats.horn_deferred);
        assert!(!out.taxonomy.is_subclass(&ex("A"), &ex("C")));
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}

/// A small Horn ontology whose automata have states to defer: transitive properties
/// with inverses, symmetric transitive ones, chains into a property, a property
/// hierarchy, definitions by a class and a restriction, told subsumptions, and now and
/// then a functional property, a disjointness, a universal restriction or individuals.
fn generated(seed: u64) -> String {
    use std::fmt::Write;
    let mut rng = Rng(seed.wrapping_mul(0x2545_F491_4F6C_DD1D) ^ 0x5DEE_CE66);
    let classes = 6 + rng.below(6);
    let mut body = String::new();
    // p0 and p1 are inverses and p0 is transitive, p2 is transitive and now and then
    // symmetric, and p3 to p5 are plain, each with an inverse name
    body.push_str("TransitiveObjectProperty(:p0)\nInverseObjectProperties(:p0 :p1)\n");
    body.push_str("TransitiveObjectProperty(:p2)\nInverseObjectProperties(:p4 :p5)\n");
    if rng.chance(50) {
        body.push_str("SymmetricObjectProperty(:p2)\n");
    }
    if rng.chance(40) {
        body.push_str("SubObjectPropertyOf(ObjectPropertyChain(:p0 :p3) :p3)\n");
    }
    if rng.chance(30) {
        body.push_str("SubObjectPropertyOf(ObjectPropertyChain(:p4 :p3) :p3)\n");
    }
    if rng.chance(30) {
        body.push_str("SubObjectPropertyOf(:p4 :p0)\n");
    }
    if rng.chance(20) {
        body.push_str("SubObjectPropertyOf(:p5 :p2)\n");
    }
    if rng.chance(15) {
        body.push_str("FunctionalObjectProperty(:p5)\n");
    }
    if rng.chance(10) {
        body.push_str("InverseFunctionalObjectProperty(:p4)\n");
    }
    let class = |rng: &mut Rng| format!(":C{}", rng.below(classes));
    let role = |rng: &mut Rng| format!(":p{}", rng.below(6));
    for _ in 0..classes + rng.below(classes) {
        let (a, r, b) = (class(&mut rng), role(&mut rng), class(&mut rng));
        writeln!(body, "SubClassOf({a} ObjectSomeValuesFrom({r} {b}))").unwrap();
    }
    for d in 0..3 + rng.below(5) {
        let (a, r, b) = (class(&mut rng), role(&mut rng), class(&mut rng));
        if rng.chance(75) {
            writeln!(
                body,
                "EquivalentClasses(:D{d} ObjectIntersectionOf({a} ObjectSomeValuesFrom({r} {b})))"
            )
            .unwrap();
        } else {
            writeln!(
                body,
                "EquivalentClasses(:D{d} ObjectSomeValuesFrom({r} {b}))"
            )
            .unwrap();
        }
        if rng.chance(50) {
            let (c, s) = (class(&mut rng), role(&mut rng));
            writeln!(body, "SubClassOf({c} ObjectSomeValuesFrom({s} :D{d}))").unwrap();
        }
        if rng.chance(25) {
            let (c, s) = (class(&mut rng), role(&mut rng));
            writeln!(
                body,
                "EquivalentClasses(:E{d} ObjectIntersectionOf({c} ObjectSomeValuesFrom({s} :D{d})))"
            )
            .unwrap();
        }
    }
    for _ in 0..rng.below(4) {
        let (a, b) = (class(&mut rng), class(&mut rng));
        writeln!(body, "SubClassOf({a} {b})").unwrap();
    }
    if rng.chance(25) {
        let (a, b) = (class(&mut rng), class(&mut rng));
        writeln!(body, "DisjointClasses({a} :D0)\nSubClassOf({b} :D1)").unwrap();
    }
    if rng.chance(20) {
        let (a, r, b) = (class(&mut rng), role(&mut rng), class(&mut rng));
        writeln!(body, "SubClassOf({a} ObjectAllValuesFrom({r} {b}))").unwrap();
    }
    if rng.chance(25) {
        for i in 0..1 + rng.below(3) {
            let a = class(&mut rng);
            writeln!(body, "ClassAssertion({a} :i{i})").unwrap();
            if rng.chance(50) {
                let r = role(&mut rng);
                writeln!(body, "ObjectPropertyAssertion({r} :i{i} :i0)").unwrap();
            }
        }
    }
    // the shapes that the tables join or watch: a conjunction of two restrictions, a
    // restriction in a set of disjoint classes, alone or with another, and a told
    // subsumer of a restriction in a conjunction
    let some = |rng: &mut Rng| {
        let (r, b) = (role(rng), class(rng));
        format!("ObjectSomeValuesFrom({r} {b})")
    };
    if rng.chance(30) {
        let (x, y) = (some(&mut rng), some(&mut rng));
        writeln!(body, "EquivalentClasses(:F0 ObjectIntersectionOf({x} {y}))").unwrap();
    }
    if rng.chance(25) {
        let (x, c) = (some(&mut rng), class(&mut rng));
        writeln!(body, "DisjointClasses({x} {c})").unwrap();
    }
    if rng.chance(15) {
        let (x, y, c) = (some(&mut rng), some(&mut rng), class(&mut rng));
        writeln!(body, "DisjointClasses({x} {y} {c})").unwrap();
    }
    if rng.chance(30) {
        let (x, c) = (some(&mut rng), class(&mut rng));
        writeln!(
            body,
            "SubClassOf({x} :X0)\nEquivalentClasses(:G0 ObjectIntersectionOf(:X0 {c}))"
        )
        .unwrap();
    }
    body
}

/// The generated ontologies answer the same with the states deferred, on one and four
/// threads. `SPARKLES_DEFER_SEEDS` sets how many are compared.
#[test]
fn generated_ontologies_answer_the_same_with_the_states_deferred() {
    let seeds: u64 = std::env::var("SPARKLES_DEFER_SEEDS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(400);
    let mut deferring = 0usize;
    let mut fewer = 0usize;
    for seed in 0..seeds {
        let body = generated(seed);
        let axioms = doc(&body);
        let threads = if seed % 4 == 0 { 4 } else { 1 };
        let limits = Limits {
            threads,
            ..Limits::default()
        };
        let (eager, eager_types, _) = run(&axioms, &limits, DeferStates::Never);
        let (lazy, lazy_types, states) = run(&axioms, &limits, DeferStates::Always);
        assert_eq!(eager.consistent, lazy.consistent, "seed {seed}:\n{body}");
        assert!(eager.taxonomy == lazy.taxonomy, "seed {seed}:\n{body}");
        assert_eq!(eager_types, lazy_types, "seed {seed}:\n{body}");
        assert_eq!(eager.complete, lazy.complete, "seed {seed}:\n{body}");
        deferring += usize::from(states > 0);
        fewer += usize::from(lazy.stats.conjunctions < eager.stats.conjunctions);
    }
    // most of the default seeds have a state to defer, and many make fewer conjunctions
    if seeds >= 400 {
        assert!(deferring >= 200, "{deferring} of {seeds} defer a state");
        assert!(fewer >= 40, "{fewer} of {seeds} make fewer conjunctions");
    }
}

fn dir(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures")
        .join(name)
}

/// The cases of the differential fixtures, of the range universals and of the Horn rules
/// with individuals answer the same with the states deferred. The rooted run is off and
/// the disjunctive attempt bounded, so that the Horn rules answer whatever they take.
#[test]
fn the_fixture_suites_answer_the_same_with_the_states_deferred() {
    let mut cases: Vec<PathBuf> = ["dl603", "horn_ranges", "horn_individuals"]
        .iter()
        .flat_map(|d| std::fs::read_dir(dir(d)).unwrap())
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".ofn") && n.matches('.').count() == 1)
        })
        .collect();
    cases.sort();
    let mut checked = BTreeSet::new();
    for case in &cases {
        let axioms = ofn_read::parse(&std::fs::read_to_string(case).unwrap())
            .unwrap()
            .axioms;
        let limits = Limits {
            threads: 1,
            dl_attempt_work: Some(1),
            rooted: false,
            ..Limits::default()
        };
        let (lazy, lazy_types, states) = run(&axioms, &limits, DeferStates::Always);
        if states == 0 {
            continue;
        }
        let (eager, eager_types, _) = run(&axioms, &limits, DeferStates::Never);
        assert_eq!(eager.consistent, lazy.consistent, "{}", case.display());
        assert!(eager.taxonomy == lazy.taxonomy, "{}", case.display());
        assert_eq!(eager_types, lazy_types, "{}", case.display());
        let four = Limits {
            threads: 4,
            ..limits.clone()
        };
        let (lazy4, lazy4_types, _) = run(&axioms, &four, DeferStates::Always);
        assert!(eager.taxonomy == lazy4.taxonomy, "{}", case.display());
        assert_eq!(eager_types, lazy4_types, "{}", case.display());
        checked.insert(case.clone());
    }
    // the suites hold few transitive properties with inverses, so the count is reported
    // and not required
    eprintln!(
        "{} of {} fixtures defer a state",
        checked.len(),
        cases.len()
    );
}

#[test]
fn recursive_witnesses_keep_chain_inverse_and_late_update_consequences() {
    use std::fmt::Write;
    // An extract of the shape of ORE 1194. The two predecessors share
    // their filler but only one gets the inverse and chain consequences.
    let mut body = String::from(
        "
        InverseObjectProperties(:part :has)
        TransitiveObjectProperty(:part)
        SubObjectPropertyOf(ObjectPropertyChain(:part :to) :via)
        ObjectPropertyRange(:part :R)
        SubClassOf(:Y :Base)
        SubClassOf(:Y ObjectSomeValuesFrom(:to :End))
        SubClassOf(:X ObjectSomeValuesFrom(:part :Base))
        SubClassOf(:Other ObjectSomeValuesFrom(:part :Y))
        SubClassOf(:X ObjectAllValuesFrom(:via :Mark))
        SubClassOf(:X ObjectAllValuesFrom(:part :OnlyX))
        SubClassOf(ObjectSomeValuesFrom(:to ObjectIntersectionOf(:End :Mark)) :Hit)
        SubClassOf(ObjectSomeValuesFrom(:has :X) :Inverse)
        SubClassOf(ObjectSomeValuesFrom(:part ObjectIntersectionOf(:Hit :Inverse :OnlyX :R)) :Goal)
        ClassAssertion(:X :x)
        ClassAssertion(:Other :o)
    ",
    );
    for i in 0..40 {
        writeln!(body, "SubClassOf(:A{i} ObjectSomeValuesFrom(:part :A{i}))").unwrap();
        writeln!(body, "SubClassOf(:Y :A{i})").unwrap();
    }
    let base = doc(&body);
    let late = doc("SubClassOf(:X ObjectSomeValuesFrom(:part :Y))");
    let mut both = base.clone();
    both.extend_from_slice(&late);
    let limits = Limits::default();
    let (before, _) = same_answers("before", &base, &limits);
    let (after, _) = same_answers("after", &both, &limits);
    let old = super::saturate::R3S.replace(false);
    let mut baseline = Classifier::of(&both);
    let unshared = with_defer_states(DeferStates::Never, || baseline.classify(&limits));
    super::saturate::R3S.set(old);
    let unshared = unshared.unwrap();
    assert!(
        !baseline
            .sat
            .index
            .as_ref()
            .unwrap()
            .horn
            .as_ref()
            .unwrap()
            .share_successors
    );
    assert!(unshared.complete && after.taxonomy == unshared.taxonomy);
    assert!(!before.taxonomy.is_subclass(&ex("X"), &ex("Goal")));
    assert!(after.complete && after.consistent);
    assert!(after.taxonomy.is_subclass(&ex("X"), &ex("Goal")));
    assert!(!after.taxonomy.is_subclass(&ex("Other"), &ex("Goal")));
    for mode in [DeferStates::Never, DeferStates::Always] {
        with_defer_states(mode, || {
            let mut k = Classifier::of(&base);
            assert!(k.classify(&limits).unwrap().taxonomy == before.taxonomy);
            assert!(
                k.sat
                    .index
                    .as_ref()
                    .unwrap()
                    .horn
                    .as_ref()
                    .unwrap()
                    .share_successors
            );
            k.add(&late);
            assert!(k.classify(&limits).unwrap().taxonomy == after.taxonomy);
            k.remove(&late);
            assert!(k.classify(&limits).unwrap().taxonomy == before.taxonomy);
        });
    }
}

#[test]
fn skewed_successors_require_one_witness_and_keep_each_owners_conjunction() {
    use std::fmt::Write;
    let mut body = String::from(
        "
        InverseObjectProperties(:r :inv)
        SubObjectPropertyOf(:s :r)
        SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:P :Q)) :Both)
        SubClassOf(ObjectIntersectionOf(:Both :Marked) :Selected)
        SubClassOf(:PQ :P) SubClassOf(:PQ :Q)
        SubClassOf(:Positive ObjectSomeValuesFrom(:s :PQ))
        SubClassOf(:Positive :Marked)
        SubClassOf(:Other ObjectSomeValuesFrom(:s :PQ))
        SubClassOf(:Split :Marked)
        ClassAssertion(:Positive :alice) ClassAssertion(:Split :bob)",
    );
    for i in 0..256 {
        let label = if i % 2 == 0 { "P" } else { "Q" };
        writeln!(
            body,
            "SubClassOf(:F{i} :{label})
            SubClassOf(:Split ObjectSomeValuesFrom(:r :F{i}))
            SubClassOf(:Split ObjectSomeValuesFrom(:s :F{i}))"
        )
        .unwrap();
    }
    let input = doc(&body);
    let (out, _) = same_answers("skew", &input, &Limits::default());
    assert!(out.complete);
    assert!(out.taxonomy.is_subclass(&ex("Positive"), &ex("Selected")));
    assert!(out.taxonomy.is_subclass(&ex("Other"), &ex("Both")));
    assert!(!out.taxonomy.is_subclass(&ex("Other"), &ex("Selected")));
    assert!(!out.taxonomy.is_subclass(&ex("Split"), &ex("Both")));
    eprintln!(
        "skewed Horn closure: {} conclusions, peak {} bytes",
        out.stats.conclusions, out.stats.peak_memory
    );
}

fn predicted_component(refuse: bool) -> (super::Stats, bool, usize, usize) {
    use std::cell::Cell;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    const SCRATCH: usize = 8 << 20;
    let axioms = doc(&family(4, 3, 3));
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let requested = Arc::new(AtomicUsize::new(0));
    let observed = requested.clone();
    let limits = Limits {
        threads: 1,
        charge: Some(Arc::new(move |n| {
            observed.fetch_max(n, Ordering::Relaxed);
            !refuse || n < SCRATCH / 2
        })),
        ..Limits::default()
    };
    let admitted = Arc::new(AtomicUsize::new(0));
    let session = super::certified::Session {
        limits: &limits,
        admitted: &admitted,
        held: 4096,
        peak: Cell::new(0),
        defer: Cell::new(false),
    };
    let mut sat = super::Saturation::new();
    let (_, tax, stats) = with_defer_states(DeferStates::Predict(SCRATCH), || {
        session.exact(&mut sat, &rows, None, 2048, true)
    })
    .unwrap()
    .unwrap();
    let deferred = sat.uses_deferred_states();
    assert!(!session.defer.get());
    assert_eq!(
        tax,
        run(&axioms, &Limits::default(), DeferStates::Never)
            .0
            .taxonomy
    );
    (
        stats,
        deferred,
        requested.load(Ordering::Relaxed),
        session.peak.get(),
    )
}

#[test]
fn r2_speculation_admits_overlap_and_retries_eagerly_on_pool_refusal() {
    for refuse in [true, false] {
        let (stats, deferred, requested, peak) = predicted_component(refuse);
        assert!(
            requested > 4 << 20,
            "no shared request for scratch, largest was {requested}"
        );
        assert_eq!(deferred, !refuse);
        assert_eq!(peak > (8 << 20) + 4096 + 2048, !refuse);
        assert_eq!(stats.peak_memory > (8 << 20) + 4096 + 2048, !refuse);
    }
}

#[test]
fn r2_successful_prediction_is_not_a_budget_retry() {
    let (stats, deferred, _, _) = predicted_component(false);
    assert!(deferred);
    assert!(!stats.horn_deferred);
    assert!(!stats.horn_over_budget);
}

#[test]
fn r2_absent_certificate_retains_the_accepted_scratch_peak() {
    let axioms = doc("InverseObjectProperties(:r :s)
        SubClassOf(:A ObjectSomeValuesFrom(:r :B))
        SubClassOf(:B ObjectAllValuesFrom(:s :C))");
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let limits = Limits {
        threads: 1,
        ..Limits::default()
    };
    let mut sat = super::Saturation::new();
    sat.skip_dl = true;
    sat.predict_defer = true;
    let result = with_defer_states(DeferStates::Predict(8 << 20), || {
        sat.run(
            &rows,
            None,
            0,
            &limits,
            &Default::default(),
            &mut 0,
            true,
            super::AttemptProvenance::Ineligible,
        )
    });
    assert!(sat.defer_found_none);
    assert!(
        matches!(result, Err(super::Error::Memory {used, ..}) if used > 8 << 20 && used == sat.accepted_peak)
    );
}

#[test]
fn r2_tier_d_fallback_can_predict_without_a_horn_overrun() {
    // Keep this attempt unrooted. With a nominal, a rooted overrun
    // can select eager Horn directly on the unrooted restart.
    let axioms = doc(&format!(
        "{} SubClassOf(:P ObjectUnionOf(:Q :R))
        SubClassOf(:Q :S) SubClassOf(:R :S)",
        family(4, 3, 3)
    ));
    let limits = Limits {
        threads: 1,
        rooted: false,
        counting: false,
        dl_attempt_work: Some(1),
        ..Limits::default()
    };
    let (out, _, states) = run(&axioms, &limits, DeferStates::Predict(8 << 20));
    assert!(out.stats.dl_attempt_over);
    assert!(states > 0);
    assert!(!out.stats.horn_deferred);
    assert!(!out.stats.horn_over_budget);
}

#[test]
fn r3_shared_partners_refuse_before_allocating_the_watch_product() {
    use std::cell::Cell;
    use std::fmt::Write;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const N: usize = 2048;
    const M: usize = 1024;
    const CAP: usize = 24 << 20;
    // The inverse links force the transitive role's automaton to unfold.
    let mut body = family(4, 3, 3);
    body.push_str("SubClassOf(:W0 ObjectSomeValuesFrom(:po :F0))\n");
    for i in 0..N {
        writeln!(body, "SubClassOf(ObjectSomeValuesFrom(:po :F{i}) :Shared)").unwrap();
    }
    for j in 0..M {
        writeln!(
            body,
            "SubClassOf(ObjectIntersectionOf(:Shared :P{j}) :Goal)"
        )
        .unwrap();
    }
    let axioms = doc(&body);
    let rows: Vec<_> = axioms.iter().map(|a| &a.kind).collect();
    let paid = Arc::new(AtomicUsize::new(0));
    let refused = Arc::new(AtomicUsize::new(0));
    let limits = Limits {
        threads: 1,
        charge: Some(Arc::new({
            let paid = paid.clone();
            let refused = refused.clone();
            move |n| {
                if paid
                    .try_update(Ordering::Relaxed, Ordering::Relaxed, |p| {
                        p.checked_add(n).filter(|&total| total <= CAP)
                    })
                    .is_err()
                {
                    refused.fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                true
            }
        })),
        ..Limits::default()
    };
    let session = super::certified::Session {
        limits: &limits,
        admitted: &Arc::new(AtomicUsize::new(0)),
        held: 0,
        peak: Cell::new(0),
        // An earlier component exhausted its eager budget.
        defer: Cell::new(true),
    };
    let mut sat = super::Saturation::new();
    let (result, sample) =
        super::numeric::tests::measure(|| session.exact(&mut sat, &rows, None, 0, true));
    eprintln!(
        "peak {} paid {} refusals {} deferred {}",
        sample.peak,
        paid.load(Ordering::Relaxed),
        refused.load(Ordering::Relaxed),
        sat.uses_deferred_states()
    );
    assert!(
        sample.peak <= CAP && sample.peak < N * M * size_of::<(u32, u64)>(),
        "allocated the watch product before refusal: {sample:?}"
    );
    assert!(refused.load(Ordering::Relaxed) > 0);
    let (_, tax, stats) = result.unwrap().unwrap();
    assert!(!sat.uses_deferred_states() && !stats.horn_deferred && !stats.horn_over_budget);
    assert_eq!(
        tax,
        run(&axioms, &Limits::default(), DeferStates::Never)
            .0
            .taxonomy
    );
}
