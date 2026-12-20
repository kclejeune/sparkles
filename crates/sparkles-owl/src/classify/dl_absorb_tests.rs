//! Tests of the guarded dispatch of Tier D's static rows and of the role schema's
//! normalization ([`super::dl_absorb`]). Every case compares the arms of one build: the
//! plain posting is the reference, and the guarded dispatch must give its answer and, on
//! one thread, its count of derived conclusions. The dispatch charges the reads of its
//! lookups to the work bound in a ledger of their own ([`derived`]), so the conclusions
//! a run derived stay comparable between the arms.

use super::dl_absorb::{FORCE, FROM_CONTEXT, FROM_VIEW, GROUND, LOCAL, ONE_WAY, ROLE};
use super::{Classification, Classifier, Error, Expansion, Limits, Saturation};
use crate::model::*;
use crate::ofn_read;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

fn parse(body: &str) -> Vec<Axiom> {
    ofn_read::parse(&format!(
        "Prefix(:=<urn:t:>) Prefix(owl:=<http://www.w3.org/2002/07/owl#>)\nOntology(\n{body}\n)"
    ))
    .unwrap()
    .axioms
}

fn limits(mode: u8, threads: usize, expansion: Expansion) -> Limits {
    Limits {
        dl_absorb: Some(mode),
        threads,
        expansion,
        ..Limits::default()
    }
}

/// What a classification claims: each class with its superclasses, the unsatisfiable
/// classes, and whether the answer is complete.
#[derive(Debug, PartialEq, Eq, Clone)]
struct Answer {
    supers: BTreeMap<String, BTreeSet<String>>,
    unsatisfiable: BTreeSet<String>,
    complete: bool,
    consistent: bool,
}

fn answer(out: &Classification) -> Answer {
    let t = &out.taxonomy;
    let name = |c: &Class| c.as_str().trim_start_matches("urn:t:").to_string();
    let mut supers = BTreeMap::new();
    for c in t.classes() {
        let n = t.node_of(c).unwrap();
        let mut up: BTreeSet<String> = t.node(n).classes.iter().map(name).collect();
        for a in t.ancestors(n) {
            up.extend(t.node(a).classes.iter().map(name));
        }
        up.remove(&name(c));
        up.remove("http://www.w3.org/2002/07/owl#Thing");
        supers.insert(name(c), up);
    }
    Answer {
        supers,
        unsatisfiable: t.unsatisfiable().map(name).collect(),
        complete: out.complete,
        consistent: out.consistent,
    }
}

fn run(axioms: &[Axiom], l: &Limits) -> Classification {
    Classifier::of(axioms).classify(l).expect("classify")
}

/// A run over the axioms in the order they are written. The kept classifier takes its
/// axioms in an order of its own, which numbers the classes of two spellings of one
/// inclusion differently, so a comparison of what two spellings derive runs here.
fn run_in_order(axioms: &[Axiom], l: &Limits) -> Classification {
    let kinds: Vec<&AxiomKind> = axioms.iter().map(|a| &a.kind).collect();
    Saturation::new()
        .classify(&kinds, None, l)
        .expect("classify")
}

/// The conclusions that a run derived: the work that its bound counts, less what the
/// guarded dispatch charged for the reads of its lookups and merges.
fn derived(out: &Classification) -> usize {
    assert!(out.stats.dl_guard_work <= out.stats.dl_work);
    out.stats.dl_work - out.stats.dl_guard_work
}

/// A run as the `el_classify` example makes it, over the logical axioms in the order
/// of the file, so that a memory limit meets the estimates that the example reports.
fn classify_file(text: &str, l: &Limits) -> Result<Classification, Error> {
    let doc = ofn_read::parse(text).unwrap();
    let kinds: Vec<&AxiomKind> = doc.axioms.iter().map(|a| &a.kind).collect();
    Saturation::new().classify(&kinds, None, l)
}

/// What the build of the directory and the classifier's retry did in a run: the
/// directories built, the admissions refused in favour of the plain postings, and the
/// runs started again with the plain postings.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Directory {
    built: usize,
    refused: usize,
    retried: usize,
}

fn watching<T>(run: impl FnOnce() -> T) -> (T, Directory) {
    use super::admission_test::{self, Point};
    let seen = Arc::new(parking_lot::Mutex::new(Directory::default()));
    let put = seen.clone();
    let out = admission_test::with_hook(
        move |pt| {
            let mut d = put.lock();
            match pt {
                Point::GuardDirectory { .. } => d.built += 1,
                Point::GuardRefused => d.refused += 1,
                Point::GuardPlainRetry => d.retried += 1,
                _ => {}
            }
        },
        run,
    );
    let d = *seen.lock();
    (out, d)
}

fn below(a: &Answer, sub: &str, sup: &str) -> bool {
    a.supers[sub].contains(sup)
}

/// The arms that only change which rows a dispatch visits, with the forced directory of
/// every atom and with the lookup over x pinned to each of its two sides, and the arms
/// with the role schema.
const DISPATCH: [u8; 8] = [
    LOCAL,
    LOCAL | FORCE,
    LOCAL | GROUND,
    LOCAL | GROUND | FORCE,
    LOCAL | GROUND | FROM_VIEW,
    LOCAL | GROUND | FROM_CONTEXT,
    LOCAL | GROUND | FORCE | FROM_VIEW,
    LOCAL | GROUND | FORCE | FROM_CONTEXT,
];
const ALL: [u8; 3] = [ROLE, LOCAL | GROUND | ROLE, LOCAL | GROUND | ROLE | FORCE];

/// The answer of the plain posting on one cautious thread, after checking that every arm
/// gives it under both expansion strategies on one thread and on four, and that the
/// dispatch arms derive exactly the conclusions of the plain posting on one thread.
fn same_everywhere(body: &str) -> Answer {
    let axioms = parse(body);
    let reference = run(&axioms, &limits(0, 1, Expansion::Cautious));
    let want = answer(&reference);
    assert!(want.complete, "the reference is complete: {body}");
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        let plain = run(&axioms, &limits(0, 1, expansion));
        assert_eq!(answer(&plain), want, "plain {expansion:?}");
        for threads in [1, 4] {
            for mode in DISPATCH.into_iter().chain(ALL) {
                let out = run(&axioms, &limits(mode, threads, expansion));
                assert_eq!(
                    answer(&out),
                    want,
                    "mode {mode} threads {threads} {expansion:?}\n{body}"
                );
                if threads == 1 && mode & ROLE == 0 {
                    assert_eq!(
                        derived(&out),
                        plain.stats.dl_work,
                        "a dispatch arm changed the derived conclusions: mode {mode} \
                         {expansion:?}\n{body}"
                    );
                    assert_eq!(
                        out.stats.conclusions, plain.stats.conclusions,
                        "a dispatch arm changed the applied conclusions: mode {mode} \
                         {expansion:?}\n{body}"
                    );
                }
            }
        }
    }
    want
}

/// `n` guarded rows of the common atom, each with its own rare partner and a head of two
/// classes below `Hit{i}`.
fn rare_rows(n: usize) -> String {
    (0..n)
        .map(|i| {
            format!(
                "SubClassOf(ObjectIntersectionOf(:Common :Rare{i}) ObjectUnionOf(:P{i} :Q{i}))\n\
                 SubClassOf(:P{i} :Hit{i}) SubClassOf(:Q{i} :Hit{i})\n"
            )
        })
        .collect()
}

/// A row fires whichever of its two premises arrives last. The common atom has a
/// directory and the rare atom keeps its plain posting, so each order of arrival takes
/// a different lookup: the rare premise last enumerates the common partner, and the common
/// premise last must find the rare one through the directory.
#[test]
fn a_guarded_row_fires_on_whichever_premise_arrives_last() {
    // the told chains delay one premise behind the other in each class
    let body = format!(
        "{}\
         SubClassOf(:CommonFirst :Common) SubClassOf(:CommonFirst :D1) SubClassOf(:D1 :D2)\n\
         SubClassOf(:D2 :D3) SubClassOf(:D3 :Rare3)\n\
         SubClassOf(:RareFirst :Rare5) SubClassOf(:RareFirst :E1) SubClassOf(:E1 :E2)\n\
         SubClassOf(:E2 :E3) SubClassOf(:E3 :Common)\n\
         SubClassOf(:OnlyCommon :Common) SubClassOf(:OnlyRare :Rare7)",
        rare_rows(12)
    );
    let a = same_everywhere(&body);
    assert!(below(&a, "CommonFirst", "Hit3"));
    assert!(below(&a, "RareFirst", "Hit5"));
    // a context with one premise only derives no head
    assert!(!below(&a, "OnlyCommon", "Hit0") && !below(&a, "OnlyRare", "Hit7"));
    for i in 0..12 {
        assert!(!below(&a, "CommonFirst", &format!("Hit{i}")) || i == 3);
        assert!(!below(&a, "RareFirst", &format!("Hit{i}")) || i == 5);
    }
}

/// The counterexample of the one-way shortcut: a dispatch that kept the row only on the
/// rare atom's posting, and so skipped every group when the common atom arrives, loses the
/// conclusion in a context whose rare premise came first. The test runs that broken
/// variant through a test-only switch and requires it to lose what the dispatch keeps, so
/// the cases above can tell the two apart.
#[test]
fn the_one_way_shortcut_loses_a_conclusion_that_the_dispatch_keeps() {
    let body = format!(
        "{}\
         SubClassOf(:RareFirst :Rare5) SubClassOf(:RareFirst :E1) SubClassOf(:E1 :E2)\n\
         SubClassOf(:E2 :E3) SubClassOf(:E3 :Common)\n\
         SubClassOf(:CommonFirst :Common) SubClassOf(:CommonFirst :D1) SubClassOf(:D1 :D2)\n\
         SubClassOf(:D2 :D3) SubClassOf(:D3 :Rare3)",
        rare_rows(12)
    );
    let axioms = parse(&body);
    let l = limits(LOCAL | GROUND, 1, Expansion::Cautious);
    let sound = answer(&run(&axioms, &l));
    assert!(below(&sound, "RareFirst", "Hit5") && below(&sound, "CommonFirst", "Hit3"));
    let one_way = limits(LOCAL | GROUND | ONE_WAY, 1, Expansion::Cautious);
    let broken = answer(&run(&axioms, &one_way));
    let kept = [("RareFirst", "Hit5"), ("CommonFirst", "Hit3")]
        .iter()
        .filter(|(sub, sup)| below(&broken, sub, sup))
        .count();
    assert!(
        kept < 2,
        "the one-way variant must lose the row whose common premise arrives last"
    );
}

/// The same counterexample over the facts of constants. The row's rare premise is a told
/// fact of one constant whose common premise follows from a chain, and the other constant
/// has them the other way round. The one-way variant of the ground lookup loses a row at a
/// constant whose common premise is the later one, and it must also lose every row of a
/// context that holds more partners than one dispatch merges, which shows that the dense
/// case reads the directory before it takes the plain posting.
#[test]
fn the_one_way_shortcut_loses_ground_and_dense_conclusions() {
    let mut body = format!(
        "{}\
         ClassAssertion(:Rare5 :a) ClassAssertion(:E1 :a) SubClassOf(:E1 :E2)\n\
         SubClassOf(:E2 :E3) SubClassOf(:E3 :Common)\n\
         ClassAssertion(:Common :b) ClassAssertion(:D1 :b) SubClassOf(:D1 :D2)\n\
         SubClassOf(:D2 :D3) SubClassOf(:D3 :Rare3)\n\
         EquivalentClasses(:Na ObjectOneOf(:a)) EquivalentClasses(:Nb ObjectOneOf(:b))\n\
         SubClassOf(:DenseRare :F1) SubClassOf(:F1 :F2) SubClassOf(:F2 :Common)\n",
        rare_rows(24)
    );
    for i in 0..24 {
        body.push_str(&format!("SubClassOf(:DenseRare :Rare{i})\n"));
    }
    let axioms = parse(&body);
    let l = limits(LOCAL | GROUND, 1, Expansion::Cautious);
    let sound = answer(&run(&axioms, &l));
    assert_eq!(
        sound,
        answer(&run(&axioms, &limits(0, 1, Expansion::Cautious)))
    );
    assert!(below(&sound, "Na", "Hit5") && below(&sound, "Nb", "Hit3"));
    assert!((0..24).all(|i| below(&sound, "DenseRare", &format!("Hit{i}"))));
    let one_way = limits(LOCAL | GROUND | ONE_WAY, 1, Expansion::Cautious);
    let broken = answer(&run(&axioms, &one_way));
    let ground = [("Na", "Hit5"), ("Nb", "Hit3")]
        .iter()
        .filter(|(sub, sup)| below(&broken, sub, sup))
        .count();
    assert!(ground < 2, "the one-way variant must lose a ground row");
    let dense = (0..24)
        .filter(|i| below(&broken, "DenseRare", &format!("Hit{i}")))
        .count();
    assert!(
        dense < 24,
        "the one-way variant must lose a dense row: {dense}"
    );
}

/// A partner that the context holds only under a condition is a partner: the directory
/// reads the stored clauses whose maximal literal is the atom, as the row's handler does,
/// and not the units alone. A unit of the partner that arrives after the conditional
/// premise is a new arrival of its own.
#[test]
fn a_conditional_partner_and_a_later_unit_both_fire_the_row() {
    let body = format!(
        "{}\
         SubClassOf(:Cond :Common) SubClassOf(:Cond ObjectUnionOf(:Rare2 :Z))\n\
         SubClassOf(:Z :Hit2)\n\
         SubClassOf(:CondCommon ObjectUnionOf(:Common :Y)) SubClassOf(:CondCommon :Rare4)\n\
         SubClassOf(:Y :Hit4)\n\
         SubClassOf(:Both ObjectUnionOf(:Common :Y)) SubClassOf(:Both ObjectUnionOf(:Rare4 :Y))\n\
         SubClassOf(:Later :Common) SubClassOf(:Later ObjectUnionOf(:Rare6 :Z6))\n\
         SubClassOf(:Z6 :W1) SubClassOf(:W1 :W2) SubClassOf(:W2 :Rare6)\n\
         SubClassOf(:Never :Common) SubClassOf(:Never ObjectUnionOf(:Rare8 :V)) ",
        rare_rows(12)
    );
    let a = same_everywhere(&body);
    assert!(below(&a, "Cond", "Hit2"));
    assert!(below(&a, "CondCommon", "Hit4"));
    assert!(below(&a, "Both", "Hit4"));
    assert!(below(&a, "Later", "Rare6") && below(&a, "Later", "Hit6"));
    // V gives no Hit8, so the row's conclusion stays conditional
    assert!(!below(&a, "Never", "Hit8"));
}

/// Successor contexts and predecessors: the common atom arrives in the context of an
/// existential restriction's filler, and the head propagates back.
#[test]
fn guarded_rows_fire_in_successor_contexts() {
    let body = format!(
        "{}\
         SubClassOf(:Holder ObjectSomeValuesFrom(:r ObjectIntersectionOf(:Common :Rare1)))\n\
         SubClassOf(ObjectSomeValuesFrom(:r :Hit1) :Found)\n\
         SubClassOf(:Other ObjectSomeValuesFrom(:r :Common))\n\
         SubClassOf(:Range ObjectSomeValuesFrom(:r :Rare9)) SubClassOf(:Range ObjectAllValuesFrom(:r :Common))\n\
         SubClassOf(ObjectSomeValuesFrom(:r :Hit9) :Found9)",
        rare_rows(12)
    );
    let a = same_everywhere(&body);
    assert!(below(&a, "Holder", "Found"));
    assert!(!below(&a, "Other", "Found"));
    assert!(below(&a, "Range", "Found9"));
}

/// A context that holds more partners than one dispatch merges takes the plain posting,
/// and a densely true control fires every row.
#[test]
fn dense_partners_take_the_plain_posting_with_the_same_answer() {
    let rows = 40;
    let mut body = rare_rows(rows);
    body.push_str("SubClassOf(:Dense :Common)\n");
    for i in 0..rows {
        body.push_str(&format!("SubClassOf(:Dense :Rare{i})\n"));
    }
    body.push_str("SubClassOf(:Half :Common)\n");
    for i in (0..rows).step_by(2) {
        body.push_str(&format!("SubClassOf(:Half :Rare{i})\n"));
    }
    let a = same_everywhere(&body);
    for i in 0..rows {
        assert!(below(&a, "Dense", &format!("Hit{i}")));
        assert_eq!(below(&a, "Half", &format!("Hit{i}")), i % 2 == 0);
    }
}

/// Ground joins: the rows meet the facts of each constant apart. Two constants hold the
/// common atom, one of them with a rare guard, and a third holds its rare guard through
/// an edge that arrives after the fact of the common atom.
#[test]
fn ground_rows_join_the_facts_of_each_constant_apart() {
    let body = format!(
        "{}\
         ClassAssertion(:Common :a) ClassAssertion(:Rare2 :a)\n\
         ClassAssertion(:Common :b)\n\
         ClassAssertion(:Common :c) ObjectPropertyAssertion(:r :d :c)\n\
         ClassAssertion(ObjectAllValuesFrom(:r :Rare4) :d)\n\
         ClassAssertion(:Rare6 :e)\n\
         EquivalentClasses(:Na ObjectOneOf(:a)) EquivalentClasses(:Nb ObjectOneOf(:b))\n\
         EquivalentClasses(:Nc ObjectOneOf(:c)) EquivalentClasses(:Ne ObjectOneOf(:e))",
        rare_rows(12)
    );
    let a = same_everywhere(&body);
    assert!(below(&a, "Na", "Hit2"));
    assert!(below(&a, "Nc", "Hit4"));
    for i in 0..12 {
        assert!(!below(&a, "Nb", &format!("Hit{i}")));
        assert!(!below(&a, "Ne", &format!("Hit{i}")));
        assert_eq!(below(&a, "Na", &format!("Hit{i}")), i == 2);
    }
}

/// A ground partner that holds only under a condition, and one that an equality of two
/// constants delivers, fire the row as a fact does.
#[test]
fn ground_rows_take_conditional_partners_and_merged_constants() {
    let body = format!(
        "{}\
         ClassAssertion(:Common :a) ClassAssertion(ObjectUnionOf(:Rare1 :Z) :a)\n\
         SubClassOf(:Z :Hit1)\n\
         ClassAssertion(:Common :b) ClassAssertion(:Rare3 :c) SameIndividual(:b :c)\n\
         EquivalentClasses(:Na ObjectOneOf(:a)) EquivalentClasses(:Nb ObjectOneOf(:b))",
        rare_rows(12)
    );
    let a = same_everywhere(&body);
    assert!(below(&a, "Na", "Hit1"));
    assert!(below(&a, "Nb", "Hit3"));
}

/// The role schema `⊤ ⊑ ∀r.¬A ⊔ H` gives the answer of `∃r.A ⊑ H`, whether the edge is
/// told before its filler or the filler arrives through a later inclusion, and with the
/// schema written under a complement on the left.
#[test]
fn the_role_schema_is_its_existential_form() {
    let schema =
        "SubClassOf(owl:Thing ObjectUnionOf(:H :K ObjectAllValuesFrom(:r ObjectComplementOf(:A))))";
    let direct = "SubClassOf(ObjectSomeValuesFrom(:r :A) ObjectUnionOf(:H :K))";
    let left = "SubClassOf(ObjectComplementOf(ObjectUnionOf(:H :K)) ObjectAllValuesFrom(:r ObjectComplementOf(:A)))";
    let rest = "SubClassOf(:H :Hit) SubClassOf(:K :Hit)\n\
        SubClassOf(:EdgeThenFiller ObjectSomeValuesFrom(:r :F)) SubClassOf(:F :F1) SubClassOf(:F1 :A)\n\
        SubClassOf(:FillerTold ObjectSomeValuesFrom(:r :A))\n\
        SubClassOf(:Cond ObjectSomeValuesFrom(:r ObjectUnionOf(:A :B))) SubClassOf(:B :A)\n\
        SubClassOf(:Open ObjectSomeValuesFrom(:r ObjectUnionOf(:A :C)))\n\
        SubClassOf(:NoEdge :A)\n\
        SubClassOf(:Blocked ObjectSomeValuesFrom(:r :A)) DisjointClasses(:Blocked :Hit)";
    let mut answers = Vec::new();
    for gci in [schema, direct, left] {
        let a = same_everywhere(&format!("{gci}\n{rest}"));
        assert!(below(&a, "EdgeThenFiller", "Hit"));
        assert!(below(&a, "FillerTold", "Hit"));
        assert!(below(&a, "Cond", "Hit"));
        assert!(!below(&a, "Open", "Hit") && !below(&a, "NoEdge", "Hit"));
        assert!(a.unsatisfiable.contains("Blocked"));
        answers.push(a);
    }
    assert!(answers.windows(2).all(|w| w[0] == w[1]));
    // the schema's clauses are those of the inclusion written with the restriction on
    // its left, so the two inputs in one order derive the same conclusions, and a run
    // without the schema's bit derives more for the first
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        let spent = |gci: &str, mode| {
            let axioms = parse(&format!("{gci}\n{rest}"));
            let out = run_in_order(&axioms, &limits(mode, 1, expansion));
            assert_eq!(answer(&out), answers[0], "{gci} mode {mode} {expansion:?}");
            (out.stats.dl_work, out.stats.conclusions)
        };
        assert_eq!(spent(schema, ROLE), spent(direct, 0), "{expansion:?}");
        assert_eq!(spent(direct, ROLE), spent(direct, 0), "{expansion:?}");
        assert!(spent(schema, 0).0 > spent(schema, ROLE).0, "{expansion:?}");
    }
    let inverse = "SubClassOf(owl:Thing ObjectUnionOf(:H :K ObjectAllValuesFrom(ObjectInverseOf(:r) ObjectComplementOf(:A))))";
    let inverse_direct =
        "SubClassOf(ObjectSomeValuesFrom(ObjectInverseOf(:r) :A) ObjectUnionOf(:H :K))";
    let more = "SubClassOf(:H :Hit) SubClassOf(:K :Hit) SubClassOf(:A ObjectSomeValuesFrom(:r :T))\n\
        SubClassOf(:P ObjectSomeValuesFrom(:r :Q)) SubClassOf(:Back ObjectSomeValuesFrom(ObjectInverseOf(:r) :A))";
    let spent = |gci: &str, mode| {
        let axioms = parse(&format!("{gci}\n{more}"));
        let out = run_in_order(&axioms, &limits(mode, 1, Expansion::Cautious));
        (answer(&out), out.stats.dl_work, out.stats.conclusions)
    };
    assert_eq!(spent(inverse, ROLE), spent(inverse_direct, 0));
    assert!(below(&spent(inverse, ROLE).0, "Back", "Hit"));
}

/// The schema over an inverse role, a role chain and a role hierarchy: the edge reaches
/// the holder from the filler's side, through a subrole and through a chain.
#[test]
fn the_role_schema_follows_inverses_hierarchies_and_chains() {
    let body = "\
        SubClassOf(owl:Thing ObjectUnionOf(:H :K ObjectAllValuesFrom(:r ObjectComplementOf(:A))))\n\
        SubClassOf(:H :Hit) SubClassOf(:K :Hit)\n\
        InverseObjectProperties(:r :ri) SubObjectPropertyOf(:s :r)\n\
        SubObjectPropertyOf(ObjectPropertyChain(:p :q) :r)\n\
        SubClassOf(:A ObjectSomeValuesFrom(:ri :Pred)) SubClassOf(:Pred ObjectAllValuesFrom(:r :A))\n\
        SubClassOf(:ByInverse ObjectSomeValuesFrom(ObjectInverseOf(:ri) :A))\n\
        SubClassOf(:BySub ObjectSomeValuesFrom(:s :A))\n\
        SubClassOf(:ByChain ObjectSomeValuesFrom(:p ObjectSomeValuesFrom(:q :A)))\n\
        SubClassOf(:Wrong ObjectSomeValuesFrom(:ri :A))\n\
        SubClassOf(owl:Thing ObjectUnionOf(:H2 :K2 ObjectAllValuesFrom(ObjectInverseOf(:r) ObjectComplementOf(:A2))))\n\
        SubClassOf(:H2 :Hit2) SubClassOf(:K2 :Hit2)\n\
        SubClassOf(:A2 ObjectSomeValuesFrom(:r :Target))";
    let a = same_everywhere(body);
    assert!(below(&a, "ByInverse", "Hit"));
    assert!(below(&a, "BySub", "Hit"));
    assert!(below(&a, "ByChain", "Hit"));
    assert!(!below(&a, "Wrong", "Hit"));
    // every r-successor of an A2 has an inverse edge back to it
    assert!(!below(&a, "A2", "Hit2"));
}

/// The filler `owl:Thing` makes the schema a domain axiom, `owl:Nothing` makes it a
/// tautology, and a schema whose other disjuncts are empty makes the restriction
/// unsatisfiable. A schema with an anonymous disjunct, two universals or a counting
/// filler keeps the plain normalization, with the same answer.
#[test]
fn the_role_schema_simplifies_at_top_and_bottom_and_declines_other_shapes() {
    let body = "\
        SubClassOf(owl:Thing ObjectUnionOf(:D1 :D2 ObjectAllValuesFrom(:r ObjectComplementOf(owl:Thing))))\n\
        SubClassOf(:D1 :Dom) SubClassOf(:D2 :Dom)\n\
        SubClassOf(:HasR ObjectSomeValuesFrom(:r :Any))\n\
        SubClassOf(owl:Thing ObjectUnionOf(:N1 :N2 ObjectAllValuesFrom(:r ObjectComplementOf(owl:Nothing))))\n\
        SubClassOf(owl:Thing ObjectAllValuesFrom(:s ObjectComplementOf(:Bad)))\n\
        SubClassOf(:ToBad ObjectSomeValuesFrom(:s :Bad))\n\
        SubClassOf(owl:Thing ObjectUnionOf(:M1 ObjectSomeValuesFrom(:t :M2) ObjectAllValuesFrom(:t ObjectComplementOf(:A))))\n\
        SubClassOf(:M1 :Mix) SubClassOf(ObjectSomeValuesFrom(:t :M2) :Mix)\n\
        SubClassOf(:Mixed ObjectSomeValuesFrom(:t :A))\n\
        SubClassOf(owl:Thing ObjectUnionOf(:T1 ObjectAllValuesFrom(:u ObjectComplementOf(:A)) ObjectAllValuesFrom(:v ObjectComplementOf(:B))))\n\
        SubClassOf(:Two ObjectIntersectionOf(ObjectSomeValuesFrom(:u :A) ObjectSomeValuesFrom(:v :B)))\n\
        SubClassOf(:One ObjectSomeValuesFrom(:u :A))";
    let a = same_everywhere(body);
    assert!(below(&a, "HasR", "Dom"));
    assert!(a.unsatisfiable.contains("ToBad"));
    assert!(below(&a, "Mixed", "Mix"));
    assert!(below(&a, "Two", "T1") && !below(&a, "One", "T1"));
    assert!(!below(&a, "HasR", "N1"));
}

/// The schema at the root: the facts of the constants replay it, with the edge asserted
/// before and after the filler's fact, and a constant with no edge stays out.
#[test]
fn the_role_schema_replays_over_root_facts() {
    let body = "\
        SubClassOf(owl:Thing ObjectUnionOf(:H :K ObjectAllValuesFrom(:r ObjectComplementOf(:A))))\n\
        SubClassOf(:H :Hit) SubClassOf(:K :Hit)\n\
        ObjectPropertyAssertion(:r :a :b) ClassAssertion(:A :b)\n\
        ClassAssertion(:A :d) ObjectPropertyAssertion(:r :c :d)\n\
        ObjectPropertyAssertion(:r :e :f) ClassAssertion(ObjectUnionOf(:A :G) :f) SubClassOf(:G :A)\n\
        ObjectPropertyAssertion(:r :g :h)\n\
        EquivalentClasses(:Na ObjectOneOf(:a)) EquivalentClasses(:Nc ObjectOneOf(:c))\n\
        EquivalentClasses(:Ne ObjectOneOf(:e)) EquivalentClasses(:Ng ObjectOneOf(:g))\n\
        EquivalentClasses(:Nb ObjectOneOf(:b))";
    let a = same_everywhere(body);
    assert!(below(&a, "Na", "Hit") && below(&a, "Nc", "Hit") && below(&a, "Ne", "Hit"));
    assert!(!below(&a, "Ng", "Hit") && !below(&a, "Nb", "Hit"));
}

/// An unconditional disjunction has no rare trigger and keeps its seed in every context:
/// with a disjointness and a denial it forces the other disjunct without a positive
/// premise of either.
#[test]
fn unconditional_disjunctions_keep_their_seed() {
    let body = format!(
        "{}\
         SubClassOf(owl:Thing ObjectUnionOf(:Left :Right)) DisjointClasses(:Left :NotLeft)\n\
         SubClassOf(:X :NotLeft) SubClassOf(:Y :Common)",
        rare_rows(10)
    );
    let a = same_everywhere(&body);
    assert!(below(&a, "X", "Right"));
    assert!(!below(&a, "Y", "Right") && !below(&a, "Y", "Left"));
}

/// The directory's bytes are admitted with the index: a memory limit below what the index
/// needs refuses the run before the directory is built, a limit that admits it gives the
/// answer of the plain posting, and no limit in between gives a different answer.
#[test]
fn the_directory_is_admitted_under_the_memory_limit() {
    let mut body = rare_rows(96);
    for j in 0..24 {
        body.push_str(&format!("SubClassOf(:X{j} :Common)\n"));
        if j % 6 == 0 {
            body.push_str(&format!("SubClassOf(:X{j} :Rare{j})\n"));
        }
    }
    let axioms = parse(&body);
    let plain = run(&axioms, &limits(0, 1, Expansion::Cautious));
    let guarded = run(&axioms, &limits(LOCAL | GROUND, 1, Expansion::Cautious));
    let want = answer(&plain);
    assert_eq!(answer(&guarded), want);
    // the directory is the difference of the two estimates
    assert!(guarded.stats.peak_memory > plain.stats.peak_memory);
    let directory = guarded.stats.memory - plain.stats.memory;
    assert!(directory > 0 && directory < 16 * 1024, "{directory}");
    let mut refused = 0;
    let mut answered = 0;
    let top = guarded.stats.peak_memory + 4096;
    let mut cap = top;
    while cap > 1024 {
        let l = Limits {
            max_memory: Some(cap),
            ..limits(LOCAL | GROUND, 1, Expansion::Cautious)
        };
        match Classifier::of(&axioms).classify(&l) {
            Ok(out) => {
                answered += 1;
                // a run within its limit either answers in full or reports what it left
                // out, and never claims a superclass the reference lacks
                let got = answer(&out);
                if got.complete {
                    assert_eq!(got, want, "cap {cap}");
                } else {
                    for (c, up) in &got.supers {
                        assert!(up.is_subset(&want.supers[c]), "cap {cap} class {c}");
                    }
                }
                assert!(out.stats.peak_memory <= cap, "cap {cap}");
            }
            Err(Error::Memory { .. }) => refused += 1,
            Err(e) => panic!("cap {cap}: {e:?}"),
        }
        cap = cap * 7 / 8;
    }
    assert!(answered > 0 && refused > 0);
    // a refused run leaves nothing behind: the same classifier answers with room
    let mut kept = Classifier::of(&axioms);
    let tight = Limits {
        max_memory: Some(2048),
        ..limits(LOCAL | GROUND, 1, Expansion::Cautious)
    };
    assert!(matches!(kept.classify(&tight), Err(Error::Memory { .. })));
    let again = kept
        .classify(&limits(LOCAL | GROUND, 1, Expansion::Cautious))
        .unwrap();
    assert_eq!(answer(&again), want);
}

/// The directory is admitted beside the index that it joins. The caller admits the index
/// only after the build, so a build that admitted the directory's bytes alone would
/// allocate it under a limit that the index with the directory then exceeds. Under each
/// limit and each pool allowance of a sweep, a build that allocates the directory holds
/// room for the whole index, and a build that has no such room allocates none and keeps
/// the plain postings.
#[test]
fn the_directory_is_allocated_only_with_room_for_the_index() {
    use super::admission_test::{self, Point};
    let mut body = rare_rows(96);
    for j in 0..24 {
        body.push_str(&format!(
            "SubClassOf(:X{j} :Common) SubClassOf(:X{j} :Rare{j})\n"
        ));
    }
    let axioms = parse(&body);
    let mode = LOCAL | GROUND;
    // what the build held when it allocated the directory, if it did
    let built = |l: &Limits| {
        let seen = Arc::new(parking_lot::Mutex::new(None));
        let put = seen.clone();
        let out = admission_test::with_hook(
            move |pt| {
                if let Point::GuardDirectory {
                    charged,
                    directory,
                    index,
                } = pt
                {
                    *put.lock() = Some((charged, directory, index));
                }
            },
            || Classifier::of(&axioms).classify(l),
        );
        let at = *seen.lock();
        (out, at)
    };
    let (free, at) = built(&limits(mode, 1, Expansion::Cautious));
    let free = free.unwrap();
    let (charged, directory, index) = at.expect("the run builds a directory");
    assert!(directory > 0 && index > directory);
    assert!(charged + directory >= index);
    let (_, none) = built(&limits(0, 1, Expansion::Cautious));
    assert!(none.is_none(), "the plain arm builds no directory");

    let top = free.stats.peak_memory + 4096;
    let (mut allocated, mut refused_before) = (0, 0);
    for step in 1..=160 {
        let cap = top * step / 160;
        let l = Limits {
            max_memory: Some(cap),
            ..limits(mode, 1, Expansion::Cautious)
        };
        let (out, at) = built(&l);
        match at {
            Some((charged, directory, index)) => {
                allocated += 1;
                assert!(charged + directory >= index, "cap {cap}");
                assert!(
                    index <= cap,
                    "cap {cap} allocated a directory in {index} bytes"
                );
            }
            None => {
                // a build that admits no directory keeps the plain postings, and the
                // limit then decides the run as it decides one without the directory
                refused_before += 1;
                match out {
                    Ok(o) if o.complete => assert_eq!(answer(&o), answer(&free), "cap {cap}"),
                    Ok(_) | Err(Error::Memory { .. }) => {}
                    Err(e) => panic!("cap {cap}: {e:?}"),
                }
            }
        }
    }
    assert!(allocated > 0 && refused_before > 0);

    let granted = Arc::new(AtomicUsize::new(0));
    let count = granted.clone();
    let counting = Limits {
        charge: Some(Arc::new(move |b| {
            count.fetch_add(b, Ordering::Relaxed);
            true
        })),
        ..limits(mode, 1, Expansion::Cautious)
    };
    let (out, at) = built(&counting);
    assert_eq!(answer(&out.unwrap()), answer(&free));
    let (charged, directory, index) = at.expect("the pooled run builds a directory");
    assert!(charged + directory >= index);
    let total = granted.load(Ordering::Relaxed);
    let (mut allocated, mut refused_before) = (0, 0);
    for step in 1..=160 {
        let allowance = total * step / 160;
        let seen = Arc::new(AtomicUsize::new(0));
        let pool = seen.clone();
        let l = Limits {
            charge: Some(Arc::new(move |b| {
                // a refused grant is not counted as given
                let had = pool.load(Ordering::Relaxed);
                let fits = had + b <= allowance;
                if fits {
                    pool.store(had + b, Ordering::Relaxed);
                }
                fits
            })),
            ..limits(mode, 1, Expansion::Cautious)
        };
        let (out, at) = built(&l);
        match at {
            Some((charged, directory, index)) => {
                allocated += 1;
                assert!(charged + directory >= index, "allowance {allowance}");
                assert!(
                    index <= allowance,
                    "allowance {allowance} allocated a directory in {index} bytes"
                );
            }
            None => {
                refused_before += 1;
                match out {
                    Ok(o) if o.complete => {
                        assert_eq!(answer(&o), answer(&free), "allowance {allowance}");
                    }
                    Ok(_) | Err(Error::Memory { .. }) => {}
                    Err(e) => panic!("allowance {allowance}: {e:?}"),
                }
            }
        }
    }
    assert!(allocated > 0 && refused_before > 0);
}

/// A parent pool that refuses a grant stops the run as the memory limit does, at every
/// grant, the directory's among them, and the grants of a refused run are given back by
/// the classifier's own accounting: the next run under a generous pool answers in full.
#[test]
fn a_refusing_pool_stops_the_run_at_every_grant() {
    let mut body = rare_rows(64);
    for j in 0..12 {
        body.push_str(&format!(
            "SubClassOf(:X{j} :Common) SubClassOf(:X{j} :Rare{j})\n"
        ));
    }
    let axioms = parse(&body);
    let want = answer(&run(&axioms, &limits(0, 1, Expansion::Cautious)));
    let granted = Arc::new(AtomicUsize::new(0));
    let count = granted.clone();
    let counting = Limits {
        charge: Some(Arc::new(move |b| {
            count.fetch_add(b, Ordering::Relaxed);
            true
        })),
        ..limits(LOCAL | GROUND, 1, Expansion::Cautious)
    };
    assert_eq!(answer(&run(&axioms, &counting)), want);
    let total = granted.load(Ordering::Relaxed);
    assert!(total > 0);
    let mut refused = 0;
    for step in 1..=24 {
        let allowance = total * step / 24;
        let seen = Arc::new(AtomicUsize::new(0));
        let pool = seen.clone();
        let l = Limits {
            charge: Some(Arc::new(move |b| {
                pool.fetch_add(b, Ordering::Relaxed) + b <= allowance
            })),
            ..limits(LOCAL | GROUND, 1, Expansion::Cautious)
        };
        let mut k = Classifier::of(&axioms);
        match k.classify(&l) {
            Ok(out) => {
                let got = answer(&out);
                if got.complete {
                    assert_eq!(got, want, "allowance {allowance}");
                }
            }
            Err(Error::Memory { .. }) => {
                refused += 1;
                let again = k
                    .classify(&limits(LOCAL | GROUND, 1, Expansion::Cautious))
                    .unwrap();
                assert_eq!(answer(&again), want, "retry after allowance {allowance}");
            }
            Err(e) => panic!("allowance {allowance}: {e:?}"),
        }
    }
    assert!(refused > 0);
}

/// A run cancelled after any number of polls fails as cancelled or answers in full, and
/// the classifier then answers as a clean one does.
fn cancelled_at_each_step(axioms: &[Axiom], mode: u8) {
    let want = answer(&run(axioms, &limits(0, 1, Expansion::Cautious)));
    let polls = Arc::new(AtomicUsize::new(0));
    let count = polls.clone();
    let counted = Limits {
        cancelled: Some(Arc::new(move || {
            count.fetch_add(1, Ordering::Relaxed);
            false
        })),
        ..limits(mode, 1, Expansion::Cautious)
    };
    assert_eq!(answer(&run(axioms, &counted)), want);
    let total = polls.load(Ordering::Relaxed);
    assert!(total > 8, "the run polls: {total}");
    let mut cancelled = 0;
    for step in 0..16 {
        let after = total * step / 16;
        let seen = Arc::new(AtomicUsize::new(0));
        let poll = seen.clone();
        let l = Limits {
            cancelled: Some(Arc::new(move || {
                poll.fetch_add(1, Ordering::Relaxed) >= after
            })),
            ..limits(mode, 1, Expansion::Cautious)
        };
        let mut k = Classifier::of(axioms);
        match k.classify(&l) {
            Ok(out) => assert_eq!(answer(&out), want, "cancel after {after}"),
            Err(Error::Cancelled) => {
                cancelled += 1;
                let again = k.classify(&limits(mode, 1, Expansion::Cautious)).unwrap();
                assert_eq!(answer(&again), want, "retry after {after}");
            }
            Err(e) => panic!("cancel after {after}: {e:?}"),
        }
    }
    assert!(cancelled > 0);
}

/// Cancellation is polled inside the directory's lookups. The second ontology gives the
/// common atom more groups than the meter leaves between two checks of the bounds, and
/// reads the directory from its own side, so that each lookup alone reaches a check. The
/// meter's own counts show that: the lookups add their reads and their checks to the
/// run's, and no stretch between two checks passes the meter's cadence.
#[test]
fn a_cancelled_run_publishes_nothing_and_a_retry_matches_cold() {
    use super::dl_rules::{METER_CHECK, WORK_READS, meter_probe};
    let mut body = rare_rows(200);
    for j in 0..64 {
        body.push_str(&format!("SubClassOf(:X{j} :Common)\n"));
        if j % 8 == 0 {
            body.push_str(&format!("SubClassOf(:X{j} :Rare{j})\n"));
        }
    }
    cancelled_at_each_step(&parse(&body), LOCAL | GROUND);

    let groups = METER_CHECK + 300;
    let holders = 24;
    let mut body = rare_rows(groups);
    for j in 0..holders {
        body.push_str(&format!("SubClassOf(:X{j} :Common)\n"));
        if j % 8 == 0 {
            body.push_str(&format!("SubClassOf(:X{j} :Rare{j})\n"));
        }
    }
    let wide = parse(&body);
    let mode = LOCAL | GROUND | FROM_VIEW;
    let _ = meter_probe::take();
    let plain = run(&wide, &limits(0, 1, Expansion::Cautious));
    let (plain_reads, plain_checks, _) = meter_probe::take();
    let guarded = run(&wide, &limits(mode, 1, Expansion::Cautious));
    let (reads, checks, most) = meter_probe::take();
    assert_eq!(answer(&guarded), answer(&plain));
    assert_eq!(derived(&guarded), plain.stats.dl_work);
    assert_eq!(guarded.stats.conclusions, plain.stats.conclusions);
    // the reads of those lookups are charged to the work bound, a conclusion for every
    // sixteen, where the plain posting charges nothing for the rows it visits in vain
    assert!(
        guarded.stats.dl_guard_work >= holders * groups / WORK_READS,
        "{} conclusions charged for the lookups",
        guarded.stats.dl_guard_work
    );
    assert_eq!(plain.stats.dl_guard_work, 0);
    // each class that holds the common atom reads every group of the directory once
    assert!(
        reads >= plain_reads + holders * groups,
        "{reads} reads against {plain_reads} of the plain posting"
    );
    // and each of those lookups alone passes a check of the bounds
    assert!(
        checks >= plain_checks + holders,
        "{checks} checks for {reads} reads against {plain_checks} for {plain_reads}"
    );
    assert!(most <= METER_CHECK, "{most} reads between two checks");
    cancelled_at_each_step(&wide, mode);
}

/// A tight bound on derived conclusions. The dispatch arms derive the conclusions of the
/// plain posting and charge the reads of their lookups on top, so they miss every bound
/// that the plain posting misses, pass the bound that their own work reaches with the
/// plain posting's answer, and fall back in between, where only the charge of the
/// lookups passes the bound.
#[test]
fn a_tight_work_bound_counts_the_lookups_with_the_conclusions() {
    let mut body = rare_rows(24);
    for j in 0..24 {
        body.push_str(&format!(
            "SubClassOf(:X{j} :Common) SubClassOf(:X{j} :Rare{j})\n"
        ));
    }
    let axioms = parse(&body);
    let full = run(&axioms, &limits(0, 1, Expansion::Cautious));
    assert!(full.complete && full.stats.dl_work > 8);
    let at = |mode, bound| {
        let l = Limits {
            dl_attempt_work: Some(bound),
            dl_work: Some(bound),
            ..limits(mode, 1, Expansion::Cautious)
        };
        run(&axioms, &l)
    };
    let seen = |out: &Classification| (answer(out), out.stats.dl_attempt_over, derived(out));
    for mode in DISPATCH {
        let free = run(&axioms, &limits(mode, 1, Expansion::Cautious));
        assert_eq!(derived(&free), full.stats.dl_work, "mode {mode}");
        let charged = free.stats.dl_guard_work;
        assert!(charged > 0, "mode {mode} charges its lookups");
        // below the plain posting's work both arms fall back alike
        for bound in [1, full.stats.dl_work / 2] {
            assert_eq!(
                seen(&at(mode, bound)),
                seen(&at(0, bound)),
                "bound {bound} mode {mode}"
            );
        }
        // at its own work, and above it, the arm answers as the plain posting does
        for bound in [free.stats.dl_work, free.stats.dl_work * 2] {
            let out = at(mode, bound);
            assert_eq!(answer(&out), answer(&full), "bound {bound} mode {mode}");
            assert!(!out.stats.dl_attempt_over, "bound {bound} mode {mode}");
            assert_eq!(
                out.stats.dl_work, free.stats.dl_work,
                "bound {bound} mode {mode}"
            );
        }
        // at the plain posting's own work only the charge of the lookups can pass the
        // bound: the arm falls back and claims nothing wrong, or it finished before a
        // check of the bound came, with the plain posting's answer
        let between = at(mode, full.stats.dl_work);
        if between.stats.dl_attempt_over {
            assert!(!between.complete, "mode {mode}");
            let got = answer(&between);
            for (c, up) in &got.supers {
                assert!(
                    up.is_subset(&answer(&full).supers[c]),
                    "mode {mode} class {c}"
                );
            }
        } else {
            assert_eq!(answer(&between), answer(&full), "mode {mode}");
        }
        assert!(at(0, full.stats.dl_work).complete, "mode {mode}");
    }
}

/// A context that reads a wide directory and holds few of its partners does many reads
/// for little derived work. The reads are charged, so a bound on derived conclusions that
/// the plain posting stays within ends the run once the lookups alone have passed it,
/// and the run falls back as it does past any work bound.
#[test]
fn unproductive_lookups_are_bounded_by_the_work_bound() {
    use super::dl_rules::WORK_READS;
    let groups = 1200;
    let holders = 32;
    let mut body = rare_rows(groups);
    for j in 0..holders {
        body.push_str(&format!("SubClassOf(:X{j} :Common)\n"));
    }
    let axioms = parse(&body);
    let mode = LOCAL | GROUND | FROM_VIEW;
    let plain = run(&axioms, &limits(0, 1, Expansion::Cautious));
    let free = run(&axioms, &limits(mode, 1, Expansion::Cautious));
    assert!(plain.complete);
    assert_eq!(answer(&free), answer(&plain));
    assert_eq!(derived(&free), plain.stats.dl_work);
    let charged = free.stats.dl_guard_work;
    // no holder has a partner, so every read of the lookups is in vain
    assert!(charged >= holders * groups / WORK_READS, "{charged}");
    let bound = plain.stats.dl_work + charged / 2;
    let at = |mode| {
        let l = Limits {
            dl_attempt_work: Some(bound),
            dl_work: Some(bound),
            ..limits(mode, 1, Expansion::Cautious)
        };
        run(&axioms, &l)
    };
    let kept = at(0);
    assert!(kept.complete && !kept.stats.dl_attempt_over);
    let over = at(mode);
    assert!(over.stats.dl_attempt_over, "the lookups pass the bound");
    assert!(!over.complete);
    let want = answer(&plain);
    for (c, up) in &answer(&over).supers {
        assert!(up.is_subset(&want.supers[c]), "class {c}");
    }
}

/// Lookups of a few reads each are charged as one long lookup of as many reads is. Each
/// class that holds the common atom reads a directory of eight groups, half of a
/// conclusion's reads, and the reads that one lookup leaves short of a conclusion wait for
/// the next, across the contexts' activations and on one thread and on four.
#[test]
fn short_lookups_carry_their_reads_to_the_next() {
    use super::dl_rules::WORK_READS;
    let groups = 8;
    let holders = 96;
    let mut body = rare_rows(groups);
    for j in 0..holders {
        body.push_str(&format!("SubClassOf(:X{j} :Common)\n"));
    }
    let axioms = parse(&body);
    assert!(groups < WORK_READS);
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        let plain = run(&axioms, &limits(0, 1, expansion));
        assert!(plain.complete);
        let mut charged = Vec::new();
        for threads in [1, 4] {
            let out = run(
                &axioms,
                &limits(LOCAL | GROUND | FROM_VIEW, threads, expansion),
            );
            assert_eq!(
                answer(&out),
                answer(&plain),
                "{threads} threads {expansion:?}"
            );
            // every holder reads the eight groups, and no lookup alone makes a conclusion
            assert!(
                out.stats.dl_guard_work >= holders * groups / WORK_READS,
                "{} conclusions for {holders} lookups of {groups} groups, {threads} threads \
                 {expansion:?}",
                out.stats.dl_guard_work
            );
            if threads == 1 {
                assert_eq!(derived(&out), plain.stats.dl_work, "{expansion:?}");
            }
            charged.push(out.stats.dl_guard_work);
        }
        // a run in steps charges the same on every schedule
        if limits(0, 4, expansion).dl_steps() {
            assert_eq!(charged[0], charged[1], "{expansion:?}");
        }
    }
}

/// A kept classifier: adding and removing guarded rows, rare guards and role schemas
/// between runs gives the answer of a clean classifier over the same axioms, in every arm.
#[test]
fn kept_runs_match_clean_runs_across_edits() {
    let base = parse(&format!(
        "{}\
         SubClassOf(:X :Common) SubClassOf(:X :Rare1)\n\
         SubClassOf(:Y :Common)\n\
         SubClassOf(:W ObjectSomeValuesFrom(:r :A))",
        rare_rows(10)
    ));
    let steps: Vec<(bool, Vec<Axiom>)> = vec![
        (true, parse("SubClassOf(:Y :Rare4)")),
        (
            true,
            parse(
                "SubClassOf(ObjectIntersectionOf(:Common :Rare1) ObjectUnionOf(:New1 :New2)) SubClassOf(:New1 :NewHit) SubClassOf(:New2 :NewHit)",
            ),
        ),
        (
            true,
            parse(
                "SubClassOf(owl:Thing ObjectUnionOf(:H :K ObjectAllValuesFrom(:r ObjectComplementOf(:A)))) SubClassOf(:H :RHit) SubClassOf(:K :RHit)",
            ),
        ),
        (false, parse("SubClassOf(:X :Rare1)")),
        (
            false,
            parse("SubClassOf(ObjectIntersectionOf(:Common :Rare4) ObjectUnionOf(:P4 :Q4))"),
        ),
        (
            false,
            parse(
                "SubClassOf(owl:Thing ObjectUnionOf(:H :K ObjectAllValuesFrom(:r ObjectComplementOf(:A))))",
            ),
        ),
        (
            true,
            parse("SubClassOf(ObjectSomeValuesFrom(:r :A) ObjectUnionOf(:H :K))"),
        ),
    ];
    for mode in [
        0,
        LOCAL | GROUND | FORCE,
        LOCAL | GROUND | ROLE,
        LOCAL | GROUND | ROLE | FORCE,
    ] {
        for threads in [1, 4] {
            let l = limits(mode, threads, Expansion::Cautious);
            let reference = limits(0, 1, Expansion::Cautious);
            let mut kept = Classifier::of(&base);
            let mut current = base.clone();
            assert_eq!(
                answer(&kept.classify(&l).unwrap()),
                answer(&run(&current, &reference))
            );
            for (i, (add, axioms)) in steps.iter().enumerate() {
                if *add {
                    kept.add(axioms);
                    current.extend(axioms.iter().cloned());
                } else {
                    kept.remove(axioms);
                    for a in axioms {
                        let at = current.iter().position(|c| c == a).expect("present");
                        current.remove(at);
                    }
                }
                let got = answer(&kept.classify(&l).unwrap());
                let want = answer(&run(&current, &reference));
                assert_eq!(got, want, "mode {mode} threads {threads} step {i}");
                // the same kept object answers the same again
                assert_eq!(answer(&kept.classify(&l).unwrap()), want);
            }
            let a = answer(&kept.classify(&l).unwrap());
            // the row of Rare4 was removed after Y took its guard
            assert!(below(&a, "Y", "Rare4") && !below(&a, "Y", "Hit4"));
            assert!(below(&a, "W", "RHit"));
            assert!(!below(&a, "X", "Hit1"));
        }
    }
}

/// The inputs of one answer in another order, with duplicate axioms and with renamed
/// classes give the same answer in every arm.
#[test]
fn permuted_duplicated_and_renamed_inputs_agree() {
    let mut body = rare_rows(16);
    for j in 0..12 {
        body.push_str(&format!("SubClassOf(:X{j} :Common)\n"));
        if j % 3 == 0 {
            body.push_str(&format!("SubClassOf(:X{j} :Rare{j})\n"));
        }
    }
    body.push_str(
        "SubClassOf(owl:Thing ObjectUnionOf(:H :K ObjectAllValuesFrom(:r ObjectComplementOf(:A))))\n\
         SubClassOf(:H :RHit) SubClassOf(:K :RHit) SubClassOf(:X1 ObjectSomeValuesFrom(:r :A))\n",
    );
    let want = same_everywhere(&body);
    let axioms = parse(&body);
    let mut reversed = axioms.clone();
    reversed.reverse();
    let mut doubled = axioms.clone();
    doubled.extend(axioms.iter().cloned());
    for mode in [0, LOCAL | GROUND | ROLE, LOCAL | GROUND | ROLE | FORCE] {
        for threads in [1, 4] {
            let l = limits(mode, threads, Expansion::Eager);
            assert_eq!(answer(&run(&reversed, &l)), want, "reversed {mode}");
            assert_eq!(answer(&run(&doubled, &l)), want, "doubled {mode}");
        }
    }
    // renamed classes: the same structure under names that sort the other way
    let renamed = body
        .replace(":Common", ":zCommon")
        .replace(":Rare", ":aRare")
        .replace(":X", ":mX");
    let other = same_everywhere(&renamed);
    for (c, up) in &want.supers {
        let rename = |s: &str| {
            if s == "Common" {
                "zCommon".to_string()
            } else if let Some(rest) = s.strip_prefix("Rare") {
                format!("aRare{rest}")
            } else if let Some(rest) = s.strip_prefix('X') {
                format!("mX{rest}")
            } else {
                s.to_string()
            }
        };
        let mapped: BTreeSet<String> = up.iter().map(|s| rename(s)).collect();
        assert_eq!(other.supers[&rename(c)], mapped, "{c}");
    }
}

/// The shapes of the stress measurements at a small scale: many contexts with a common
/// atom and rare guards, a conditional common atom, a biomedical shape with successor
/// contexts and an upper-ontology shape with the role schema.
#[test]
fn small_stress_shapes_agree_in_every_arm() {
    // 1, 4, 16 and 64 contexts with a common atom and rare guards
    for contexts in [1usize, 4, 16, 64] {
        let mut body = rare_rows(24);
        for j in 0..contexts {
            body.push_str(&format!("SubClassOf(:X{j} :Common)\n"));
            if j % 4 == 0 {
                body.push_str(&format!("SubClassOf(:X{j} :Rare{})\n", j % 24));
            }
        }
        let a = same_everywhere(&body);
        for j in 0..contexts {
            let hit = format!("Hit{}", j % 24);
            assert_eq!(below(&a, &format!("X{j}"), &hit), j % 4 == 0, "X{j}");
        }
    }
    // the common atom under a disjunction
    let mut cond = rare_rows(16);
    cond.push_str("SubClassOf(:Alt :Common)\n");
    for j in 0..16 {
        cond.push_str(&format!(
            "SubClassOf(:X{j} ObjectUnionOf(:Common :Alt)) SubClassOf(:X{j} :Rare{j})\n"
        ));
    }
    let a = same_everywhere(&cond);
    assert!((0..16).all(|j| below(&a, &format!("X{j}"), &format!("Hit{j}"))));
    // a disorder located in a structure, with findings as rare guards on both
    let mut bio = String::from(
        "SubClassOf(:Disorder ObjectUnionOf(:Acute :Chronic)) DisjointClasses(:Acute :Chronic)\n",
    );
    for i in 0..12 {
        bio.push_str(&format!(
            "SubClassOf(ObjectIntersectionOf(:Disorder :Finding{i}) ObjectUnionOf(:MorphA{i} :MorphB{i}))\n\
             SubClassOf(:MorphA{i} :Morphology) SubClassOf(:MorphB{i} :Morphology)\n\
             SubClassOf(ObjectIntersectionOf(:Structure :Region{i}) ObjectUnionOf(:MorphA{i} ObjectSomeValuesFrom(:hasFinding :Finding{i})))\n"
        ));
    }
    for j in 0..12 {
        bio.push_str(&format!(
            "SubClassOf(:Disease{j} :Disorder) SubClassOf(:Site{j} :Structure)\n\
             SubClassOf(:Disease{j} ObjectSomeValuesFrom(:locatedIn :Site{j}))\n"
        ));
        if j % 3 == 0 {
            bio.push_str(&format!(
                "SubClassOf(:Disease{j} :Finding{j}) SubClassOf(:Site{j} :Region{j})\n"
            ));
        }
    }
    let a = same_everywhere(&bio);
    for j in 0..12 {
        assert_eq!(below(&a, &format!("Disease{j}"), "Morphology"), j % 3 == 0);
    }
    // a covering of entities with dispositions through the role schema
    let mut upper = String::from(
        "SubClassOf(:Entity ObjectUnionOf(:Continuant :Occurrent)) DisjointClasses(:Continuant :Occurrent)\n",
    );
    for i in 0..8 {
        upper.push_str(&format!(
            "SubClassOf(ObjectIntersectionOf(:Continuant :Role{i}) ObjectUnionOf(:DispA{i} :DispB{i}))\n\
             SubClassOf(:DispA{i} :Dependent) SubClassOf(:DispB{i} :Dependent)\n\
             SubClassOf(owl:Thing ObjectUnionOf(:DispA{i} :DispB{i} ObjectAllValuesFrom(:participatesIn ObjectComplementOf(:Proc{i}))))\n\
             SubClassOf(:Proc{i} :Occurrent)\n"
        ));
    }
    for j in 0..12 {
        upper.push_str(&format!("SubClassOf(:Leaf{j} :Continuant)\n"));
        if j % 4 == 0 {
            upper.push_str(&format!("SubClassOf(:Leaf{j} :Role{})\n", j % 8));
        }
        if j % 4 == 1 {
            upper.push_str(&format!(
                "SubClassOf(:Leaf{j} ObjectSomeValuesFrom(:participatesIn :Proc{}))\n",
                j % 8
            ));
        }
    }
    let a = same_everywhere(&upper);
    for j in 0..12 {
        assert_eq!(
            below(&a, &format!("Leaf{j}"), "Dependent"),
            j % 4 < 2,
            "Leaf{j}"
        );
    }
}

/// The role schema's normal form: one clause with the negative existential in its body,
/// and no fresh class for the complement, where the plain form has a clause of every
/// context. The run derives fewer conclusions for the same answer.
#[test]
fn the_role_schema_derives_fewer_conclusions() {
    let mut body = String::new();
    for i in 0..8 {
        body.push_str(&format!(
            "SubClassOf(owl:Thing ObjectUnionOf(:H{i} :K{i} ObjectAllValuesFrom(:r ObjectComplementOf(:A{i}))))\n\
             SubClassOf(:H{i} :Hit) SubClassOf(:K{i} :Hit)\n"
        ));
    }
    for j in 0..32 {
        if j % 8 == 0 {
            body.push_str(&format!(
                "SubClassOf(:X{j} ObjectSomeValuesFrom(:r :A{}))\n",
                j / 8
            ));
        } else {
            body.push_str(&format!(
                "SubClassOf(:X{j} ObjectSomeValuesFrom(:r :X{}))\n",
                (j + 1) % 32
            ));
        }
    }
    let axioms = parse(&body);
    let plain = run(&axioms, &limits(0, 1, Expansion::Cautious));
    let absorbed = run(&axioms, &limits(ROLE, 1, Expansion::Cautious));
    assert_eq!(answer(&absorbed), answer(&plain));
    assert!(plain.complete);
    assert!(
        absorbed.stats.dl_work * 4 < plain.stats.dl_work,
        "{} against {}",
        absorbed.stats.dl_work,
        plain.stats.dl_work
    );
    let a = answer(&absorbed);
    for j in 0..32 {
        assert_eq!(below(&a, &format!("X{j}"), "Hit"), j % 8 == 0);
    }
}

/// A run that counts keeps the plain normalization of the schema, since the cardinality
/// rules read the universal restriction that the existential form would drop. Both arms
/// then normalize the same clauses and derive the same conclusions.
#[test]
fn the_role_schema_is_declined_in_a_counting_run() {
    let body = "\
        SubClassOf(owl:Thing ObjectUnionOf(:H :K ObjectAllValuesFrom(:r ObjectComplementOf(:A))))\n\
        SubClassOf(:H :Hit) SubClassOf(:K :Hit)\n\
        SubClassOf(:One ObjectMaxCardinality(1 :r))\n\
        SubClassOf(:One ObjectSomeValuesFrom(:r :A)) SubClassOf(:One ObjectSomeValuesFrom(:r :B))\n\
        SubClassOf(:B :Bhit) SubClassOf(ObjectSomeValuesFrom(:r ObjectIntersectionOf(:A :Bhit)) :Merged)\n\
        SubClassOf(:Plain ObjectSomeValuesFrom(:r :A))\n\
        SubClassOf(:Free ObjectSomeValuesFrom(:r :B))";
    let a = same_everywhere(body);
    assert!(below(&a, "One", "Hit") && below(&a, "One", "Merged"));
    assert!(below(&a, "Plain", "Hit") && !below(&a, "Plain", "Merged"));
    assert!(!below(&a, "Free", "Hit"));
    let axioms = parse(body);
    let plain = run(&axioms, &limits(0, 1, Expansion::Cautious));
    let role = run(&axioms, &limits(ROLE, 1, Expansion::Cautious));
    assert_eq!(role.stats.dl_work, plain.stats.dl_work);
}

/// A rooted run keeps the plain normalization of the schema too. The rooted rules search
/// the existential form differently, and on some ontologies with nominals, inverse roles
/// and self restrictions they pass the rooted bound that the plain form stays within.
/// Both arms then normalize the same clauses and derive the same conclusions.
#[test]
fn the_role_schema_is_declined_in_a_rooted_run() {
    let body = "\
        SubClassOf(owl:Thing ObjectUnionOf(:H :K ObjectAllValuesFrom(:r ObjectComplementOf(:A))))\n\
        SubClassOf(:H :Hit) SubClassOf(:K :Hit)\n\
        ObjectPropertyAssertion(:r :a :b) ClassAssertion(:A :b)\n\
        ObjectPropertyAssertion(:r :g :h)\n\
        EquivalentClasses(:Na ObjectOneOf(:a)) EquivalentClasses(:Ng ObjectOneOf(:g))";
    let a = same_everywhere(body);
    assert!(below(&a, "Na", "Hit") && !below(&a, "Ng", "Hit"));
    let axioms = parse(body);
    for expansion in [Expansion::Cautious, Expansion::Eager] {
        let plain = run_in_order(&axioms, &limits(0, 1, expansion));
        let role = run_in_order(&axioms, &limits(ROLE, 1, expansion));
        assert_eq!(role.stats.dl_work, plain.stats.dl_work, "{expansion:?}");
        assert_eq!(
            role.stats.conclusions, plain.stats.conclusions,
            "{expansion:?}"
        );
        assert_eq!(role.stats.clauses, plain.stats.clauses, "{expansion:?}");
    }
}

/// The review's fixture of six axioms with nominals, an inverse role and a self
/// restriction. With the role schema in its existential form the rooted run passed its
/// default bound on derived conclusions, left two axioms out and answered unknown, where
/// the plain form completes. Every arm now completes it without excluding an axiom, on
/// one thread and on four and under both expansion strategies, with the answer and the
/// work of the plain form.
#[test]
fn role_coverage_completes_rooted_in_every_arm() {
    let text = include_str!("../../tests/fixtures/dl_absorb/role-coverage.ofn");
    let reference = classify_file(text, &limits(0, 1, Expansion::Cautious)).unwrap();
    assert!(reference.complete && reference.consistent);
    let want = answer(&reference);
    for threads in [1, 4] {
        for expansion in [Expansion::Cautious, Expansion::Eager] {
            let plain = classify_file(text, &limits(0, threads, expansion)).unwrap();
            for mode in [
                0,
                ROLE,
                LOCAL | GROUND,
                super::dl_absorb::DEFAULT,
                super::dl_absorb::DEFAULT | FORCE,
            ] {
                let at = format!("mode {mode} threads {threads} {expansion:?}");
                // the default limits, as the caller of the example takes them
                let l = Limits {
                    dl_absorb: Some(mode),
                    threads,
                    expansion,
                    ..Limits::default()
                };
                let out = classify_file(text, &l).unwrap();
                assert!(out.complete && out.complete_for_taken, "{at}");
                assert!(out.consistent, "{at}");
                assert_eq!(out.consistency, plain.consistency, "{at}");
                assert!(out.incomplete.is_empty(), "{at}: {:?}", out.incomplete);
                assert!(!out.stats.dl_rooted_over, "{at}");
                assert!(!out.stats.dl_over_budget, "{at}");
                assert!(!out.stats.dl_attempt_over, "{at}");
                assert_eq!(out.stats.clauses, plain.stats.clauses, "{at}");
                assert_eq!(answer(&out), want, "{at}");
                // the schema keeps its plain form at the root, so the arm with only the
                // schema's bit runs the plain arm's clauses
                if mode == ROLE {
                    assert_eq!(out.stats.dl_work, plain.stats.dl_work, "{at}");
                    assert_eq!(out.stats.dl_guard_work, 0, "{at}");
                }
            }
            // the kept classifier takes the same path
            let doc = ofn_read::parse(text).unwrap();
            let kept = Classifier::of(&doc.axioms)
                .classify(&Limits {
                    threads,
                    expansion,
                    ..Limits::default()
                })
                .unwrap();
            assert!(kept.complete && !kept.stats.dl_rooted_over);
            assert_eq!(answer(&kept), want, "kept threads {threads} {expansion:?}");
        }
    }
}

/// The 512 guarded rows have just enough room for the plain postings.
/// A refused directory admission keeps those postings, so every arm
/// completes with the plain arm's answer and peak.
#[test]
fn guard_memory_completes_under_the_cap_of_the_plain_postings() {
    let text = include_str!("../../tests/fixtures/dl_absorb/guard-memory.ofn");
    // Use the actual footprint so changes to shared tables do not
    // inadvertently leave enough space for the optional directory.
    let cap = classify_file(text, &limits(0, 1, Expansion::Cautious))
        .unwrap()
        .stats
        .peak_memory;
    let capped = |mode: u8| Limits {
        max_memory: Some(cap),
        ..limits(mode, 1, Expansion::Cautious)
    };
    let (plain, none) = watching(|| classify_file(text, &capped(0)));
    let plain = plain.expect("the plain postings finish under the cap");
    assert_eq!(none, Directory::default());
    assert!(plain.complete && plain.stats.peak_memory <= cap);
    let want = answer(&plain);
    // without a limit the default arm builds the directory, which the cap has no room for
    let (free, built) =
        watching(|| classify_file(text, &limits(LOCAL | GROUND, 1, Expansion::Cautious)));
    let free = free.unwrap();
    assert_eq!(built.built, 1);
    assert!(free.stats.peak_memory > cap, "{}", free.stats.peak_memory);
    for mode in [
        LOCAL,
        GROUND,
        LOCAL | GROUND,
        super::dl_absorb::DEFAULT,
        super::dl_absorb::DEFAULT | FORCE,
    ] {
        let (out, seen) = watching(|| classify_file(text, &capped(mode)));
        let out = out.unwrap_or_else(|e| panic!("mode {mode} under the cap: {e:?}"));
        assert!(out.complete, "mode {mode}");
        assert_eq!(answer(&out), want, "mode {mode}");
        assert!(
            out.stats.peak_memory <= cap,
            "mode {mode}: {}",
            out.stats.peak_memory
        );
        assert!(!out.stats.dl_over_budget, "mode {mode}");
        // the directory was refused or given up, and the answer is the plain postings'
        assert!(seen.refused + seen.retried > 0, "mode {mode}: {seen:?}");
        assert_eq!(derived(&out), plain.stats.dl_work, "mode {mode}");
    }
    // on four threads and under the eager strategy too
    for (threads, expansion) in [
        (4, Expansion::Cautious),
        (1, Expansion::Eager),
        (4, Expansion::Eager),
    ] {
        let l = |mode: u8| Limits {
            max_memory: Some(cap),
            ..limits(mode, threads, expansion)
        };
        if let Ok(p) = classify_file(text, &l(0)) {
            let out = classify_file(text, &l(super::dl_absorb::DEFAULT))
                .unwrap_or_else(|e| panic!("{threads} threads {expansion:?}: {e:?}"));
            assert_eq!(answer(&out), answer(&p), "{threads} threads {expansion:?}");
            assert_eq!(out.complete, p.complete, "{threads} threads {expansion:?}");
        }
    }
}

/// The directory never costs an answer. Under every memory limit of a sweep across the
/// room that the directory needs, and under every allowance of a parent pool, a run that
/// takes the guarded dispatch answers whenever the plain postings answer under the same
/// bound, with the same answer. The fixture's peak comes after the index is built, so the
/// sweep meets the directory that was admitted and whose memory then stopped a later
/// phase, after which the run starts again with the plain postings. The admission that
/// is refused before anything is allocated is in
/// [`a_refused_directory_keeps_the_plain_postings_and_the_answer`].
#[test]
fn the_directory_never_costs_an_answer_under_a_cap_or_a_pool() {
    let text = include_str!("../../tests/fixtures/dl_absorb/guard-memory.ofn");
    let mode = LOCAL | GROUND;
    let plain_free = classify_file(text, &limits(0, 1, Expansion::Cautious)).unwrap();
    let guarded_free = classify_file(text, &limits(mode, 1, Expansion::Cautious)).unwrap();
    let want = answer(&plain_free);
    assert_eq!(answer(&guarded_free), want);
    let (low, high) = (plain_free.stats.peak_memory, guarded_free.stats.peak_memory);
    assert!(high > low);
    let room = high - low;
    let mut total = Directory::default();
    let (mut both, mut kept) = (0, 0);
    let steps = 96;
    for step in 0..=steps {
        // from below the plain postings' peak to above the directory's
        let cap = low - room / 4 + (room + room / 2) * step / steps;
        let capped = |mode: u8| Limits {
            max_memory: Some(cap),
            ..limits(mode, 1, Expansion::Cautious)
        };
        let plain = classify_file(text, &capped(0));
        let (guarded, seen) = watching(|| classify_file(text, &capped(mode)));
        total.built += seen.built;
        total.refused += seen.refused;
        total.retried += seen.retried;
        match (&plain, &guarded) {
            (Ok(p), Ok(g)) => {
                both += 1;
                assert_eq!(answer(g), answer(p), "cap {cap}");
                assert_eq!(g.complete, p.complete, "cap {cap}");
                assert!(
                    g.stats.peak_memory <= cap,
                    "cap {cap}: {}",
                    g.stats.peak_memory
                );
                if seen.built > 0 && seen.retried == 0 {
                    kept += 1;
                }
            }
            (Ok(p), Err(e)) => panic!(
                "cap {cap}: the plain postings answer (complete {}) and the directory's arm \
                 stops with {e:?} after {seen:?}",
                p.complete
            ),
            (Err(Error::Memory { .. }), Ok(g)) => {
                // the directory's arm may only answer more: nothing wrong, and within the cap
                for (c, up) in &answer(g).supers {
                    assert!(up.is_subset(&want.supers[c]), "cap {cap} class {c}");
                }
                assert!(g.stats.peak_memory <= cap, "cap {cap}");
            }
            (Err(Error::Memory { .. }), Err(Error::Memory { .. })) => {}
            (p, g) => panic!(
                "cap {cap}: {:?} and {:?}",
                p.as_ref().err(),
                g.as_ref().err()
            ),
        }
    }
    assert!(
        both > 0 && kept > 0,
        "{both} answered, {kept} with the directory"
    );
    // the fixture's peak comes after the build, so its caps give the directory up there
    assert!(total.retried > 0, "no cap gave the directory up: {total:?}");

    // the parent pool: every allowance between the two runs' grants
    let grants = |mode: u8| {
        let granted = Arc::new(AtomicUsize::new(0));
        let count = granted.clone();
        let l = Limits {
            charge: Some(Arc::new(move |b| {
                count.fetch_add(b, Ordering::Relaxed);
                true
            })),
            ..limits(mode, 1, Expansion::Cautious)
        };
        let out = classify_file(text, &l).unwrap();
        assert_eq!(answer(&out), want, "mode {mode} under a pool that grants");
        granted.load(Ordering::Relaxed)
    };
    let (low, high) = (grants(0), grants(mode));
    assert!(high >= low && low > 0, "{low} and {high}");
    let room = (high - low).max(4096);
    let pooled = |mode: u8, allowance: usize| {
        let held = Arc::new(AtomicUsize::new(0));
        let pool = held.clone();
        Limits {
            charge: Some(Arc::new(move |b| {
                // a refused grant is not counted as given
                let had = pool.load(Ordering::Relaxed);
                let fits = had + b <= allowance;
                if fits {
                    pool.store(had + b, Ordering::Relaxed);
                }
                fits
            })),
            ..limits(mode, 1, Expansion::Cautious)
        }
    };
    let mut pool_total = Directory::default();
    let mut both = 0;
    for step in 0..=steps {
        let allowance = low - room / 4 + (room + room / 2) * step / steps;
        let plain = classify_file(text, &pooled(0, allowance));
        let (guarded, seen) = watching(|| classify_file(text, &pooled(mode, allowance)));
        pool_total.built += seen.built;
        pool_total.refused += seen.refused;
        pool_total.retried += seen.retried;
        match (&plain, &guarded) {
            (Ok(p), Ok(g)) => {
                both += 1;
                assert_eq!(answer(g), answer(p), "allowance {allowance}");
                assert_eq!(g.complete, p.complete, "allowance {allowance}");
            }
            (Ok(p), Err(e)) => panic!(
                "allowance {allowance}: the plain postings answer (complete {}) and the \
                 directory's arm stops with {e:?} after {seen:?}",
                p.complete
            ),
            (Err(Error::Memory { .. }), Ok(g)) => {
                for (c, up) in &answer(g).supers {
                    assert!(
                        up.is_subset(&want.supers[c]),
                        "allowance {allowance} class {c}"
                    );
                }
            }
            (Err(Error::Memory { .. }), Err(Error::Memory { .. })) => {}
            (p, g) => panic!(
                "allowance {allowance}: {:?} and {:?}",
                p.as_ref().err(),
                g.as_ref().err()
            ),
        }
    }
    assert!(both > 0, "no allowance answered");
    assert!(
        pool_total.refused + pool_total.retried > 0,
        "no allowance gave the directory up: {pool_total:?}"
    );
}

/// A run that answers in part gives the directory up as a run that answers in full does.
/// Under every memory limit of the sweep across the room that the directory needs, a run
/// that asks for a partial answer and takes the guarded dispatch starts again with the
/// plain postings once the directory's memory stops it, whether the stop came back as a
/// partial answer or as the error of a result that does not fit. It then answers as the
/// plain postings answer under the same limit, and in full wherever they do.
#[test]
fn a_partial_run_gives_the_directory_up_for_the_plain_postings() {
    let text = include_str!("../../tests/fixtures/dl_absorb/guard-memory.ofn");
    let mode = LOCAL | GROUND;
    let plain_free = classify_file(text, &limits(0, 1, Expansion::Cautious)).unwrap();
    let guarded_free = classify_file(text, &limits(mode, 1, Expansion::Cautious)).unwrap();
    let want = answer(&plain_free);
    let (low, high) = (plain_free.stats.peak_memory, guarded_free.stats.peak_memory);
    assert!(high > low);
    let room = high - low;
    let mut total = Directory::default();
    let (mut full, mut full_after_retry) = (0, 0);
    let steps = 96;
    for step in 0..=steps {
        let cap = low - room / 4 + (room + room / 2) * step / steps;
        let capped = |mode: u8| Limits {
            max_memory: Some(cap),
            partial: true,
            ..limits(mode, 1, Expansion::Cautious)
        };
        let plain = classify_file(text, &capped(0));
        let (guarded, seen) = watching(|| classify_file(text, &capped(mode)));
        total.built += seen.built;
        total.refused += seen.refused;
        total.retried += seen.retried;
        match (&plain, &guarded) {
            (Ok(p), Ok(g)) => {
                assert_eq!(
                    g.complete, p.complete,
                    "cap {cap}: the directory's arm answers in part after {seen:?}"
                );
                assert_eq!(answer(g), answer(p), "cap {cap}");
                assert!(
                    g.stats.peak_memory <= cap,
                    "cap {cap}: {}",
                    g.stats.peak_memory
                );
                if p.complete {
                    assert_eq!(answer(g), want, "cap {cap}");
                    full += 1;
                    if seen.retried > 0 {
                        full_after_retry += 1;
                    }
                }
            }
            (Ok(p), Err(e)) => panic!(
                "cap {cap}: the plain postings answer (complete {}) and the directory's arm \
                 stops with {e:?} after {seen:?}",
                p.complete
            ),
            (Err(Error::Memory { .. }), Ok(g)) => {
                for (c, up) in &answer(g).supers {
                    assert!(up.is_subset(&want.supers[c]), "cap {cap} class {c}");
                }
                assert!(g.stats.peak_memory <= cap, "cap {cap}");
            }
            (Err(Error::Memory { .. }), Err(Error::Memory { .. })) => {}
            (p, g) => panic!(
                "cap {cap}: {:?} and {:?}",
                p.as_ref().err(),
                g.as_ref().err()
            ),
        }
    }
    assert!(full > 0, "no cap answered in full");
    // the fixture's peak comes after the build, so some cap that the plain postings fit
    // stops the run that kept the directory, which then starts again and answers in full
    assert!(
        full_after_retry > 0,
        "no partial run gave the directory up and answered in full: {total:?}"
    );
}

/// A refused admission of the directory is no refusal of the run. A pool that refuses
/// one grant and gives every other one is asked, in turn, to refuse each grant that the
/// build asks before it has the directory. Where the refused grant is the directory's
/// own, or the admission of the index that only the directory asked for ahead of the
/// caller, the build allocates no directory and the run answers in full with the plain
/// postings. No refusal gives a wrong answer.
#[test]
fn a_refused_directory_keeps_the_plain_postings_and_the_answer() {
    use super::admission_test::{self, Point};
    let mut body = rare_rows(96);
    for j in 0..24 {
        body.push_str(&format!(
            "SubClassOf(:X{j} :Common) SubClassOf(:X{j} :Rare{j})\n"
        ));
    }
    let axioms = parse(&body);
    let mode = LOCAL | GROUND;
    let plain = run(&axioms, &limits(0, 1, Expansion::Cautious));
    let want = answer(&plain);
    // the grants that the run asks before the directory is built
    let calls = Arc::new(AtomicUsize::new(0));
    let at_build = Arc::new(AtomicUsize::new(usize::MAX));
    let (count, mark, read) = (calls.clone(), at_build.clone(), calls.clone());
    let giving = Limits {
        charge: Some(Arc::new(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
            true
        })),
        ..limits(mode, 1, Expansion::Cautious)
    };
    let out = admission_test::with_hook(
        move |pt| {
            if let Point::GuardDirectory { .. } = pt {
                mark.store(read.load(Ordering::Relaxed), Ordering::Relaxed);
            }
        },
        || Classifier::of(&axioms).classify(&giving),
    );
    assert_eq!(answer(&out.unwrap()), want);
    let before = at_build.load(Ordering::Relaxed);
    assert!(before != usize::MAX && before > 0, "{before}");
    let mut kept_plain = 0;
    for k in 0..before {
        let asked = Arc::new(AtomicUsize::new(0));
        let l = Limits {
            charge: Some(Arc::new(move |_| {
                asked.fetch_add(1, Ordering::Relaxed) != k
            })),
            ..limits(mode, 1, Expansion::Cautious)
        };
        let (out, seen) = watching(|| Classifier::of(&axioms).classify(&l));
        match out {
            Ok(o) if o.complete => {
                assert_eq!(answer(&o), want, "grant {k}");
                if seen.refused > 0 {
                    // the build kept the plain postings and the run went on with them
                    assert_eq!((seen.built, seen.retried), (0, 0), "grant {k}");
                    assert_eq!(derived(&o), plain.stats.dl_work, "grant {k}");
                    assert_eq!(o.stats.dl_guard_work, 0, "grant {k}");
                    kept_plain += 1;
                }
            }
            // a grant that the run cannot do without: it falls back or stops
            Ok(o) => {
                for (c, up) in &answer(&o).supers {
                    assert!(up.is_subset(&want.supers[c]), "grant {k} class {c}");
                }
            }
            Err(Error::Memory { .. }) => {}
            Err(e) => panic!("grant {k}: {e:?}"),
        }
    }
    assert!(
        kept_plain > 0,
        "no refused grant of {before} left the run with the plain postings"
    );
}
