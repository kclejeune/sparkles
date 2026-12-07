//! Differential tests of maintained `shacl-af` runs: after every change of the data, the
//! inferences a maintained run keeps must equal those of a full run over the same state,
//! up to the names of the blank nodes the rules make.

use super::*;
use oxrdf::graph::CanonicalizationAlgorithm;
use oxrdf::{Graph, NamedNode, NamedOrBlankNode, Triple};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::store::{Store, StoreOptions};

const PREFIXES: &str = "@prefix ex: <http://ex.org/> .
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
";

/// The graph a test commits the inferred triples to, so that the terms and blank nodes
/// the run made stay in the store for the next run.
const INFERRED: &str = "urn:x-test:inferred";

/// How a step of a history was run.
#[derive(Debug, PartialEq, Eq)]
enum Ran {
    Maintained,
    Fallback(String),
}

struct Harness {
    store: Store,
    cfg: ShaclAf,
    graphs: Vec<Id>,
    kept: Option<Kept>,
    opts: ReasonOptions,
}

fn snap_all(snap: &Snapshot) -> Snapshot {
    let mut s = snap.clone();
    s.dvocab_len = u64::MAX;
    s
}

/// The triples of graph `g` of `snap`.
fn triples_of(snap: &Snapshot, g: Id) -> FxHashSet<[u64; 3]> {
    let mut out = FxHashSet::default();
    snap.scan(sparkles_core::index::Perm::Gspo, &[g.0], |c| {
        match c {
            Chunk::Block(b, s, e) => {
                out.extend((s..e).map(|i| [b.cols[1][i], b.cols[2][i], b.cols[3][i]]))
            }
            Chunk::Row(k) => {
                out.insert([k[1], k[2], k[3]]);
            }
        }
        Ok(true)
    })
    .unwrap();
    out
}

fn triple(snap: &Snapshot, t: &[u64; 3]) -> Triple {
    let s = match snap.term(Id(t[0])).expect("subject") {
        Term::NamedNode(n) => NamedOrBlankNode::NamedNode(n),
        Term::BlankNode(b) => NamedOrBlankNode::BlankNode(b),
        other => panic!("subject {other}"),
    };
    let p = match snap.term(Id(t[1])).expect("predicate") {
        Term::NamedNode(n) => n,
        other => panic!("predicate {other}"),
    };
    Triple::new(s, p, snap.term(Id(t[2])).expect("object"))
}

/// The input graph with `derived`, canonical, as N-Triples lines.
fn canonical(snap: &Snapshot, graphs: &[Id], derived: &[[u64; 3]]) -> Vec<String> {
    let snap = snap_all(snap);
    let mut g = Graph::new();
    for &gid in graphs {
        for t in triples_of(&snap, gid) {
            g.insert(&triple(&snap, &t));
        }
    }
    for t in derived {
        g.insert(&triple(&snap, t));
    }
    g.canonicalize(CanonicalizationAlgorithm::Unstable);
    let mut lines: Vec<String> = g.iter().map(|t| t.to_string()).collect();
    lines.sort();
    lines
}

/// The derived triples of a derivation.
fn derived_of(d: &Derivation) -> Vec<[u64; 3]> {
    let mut v: Vec<[u64; 3]> = d.graph.facts().collect();
    v.sort_unstable();
    v.dedup();
    v
}

impl Harness {
    fn new(ttl: &str, cfg: ShaclAf) -> Harness {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                format!("{PREFIXES}{ttl}").into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let mut h = Harness {
            store,
            cfg,
            graphs: vec![Id::DEFAULT_GRAPH],
            kept: None,
            opts: ReasonOptions::default(),
        };
        h.full_and_keep();
        h
    }

    /// A full run that keeps its state, committed.
    fn full_and_keep(&mut self) -> Option<String> {
        let mut txn = self.store.write();
        let snap = txn.base().clone();
        let (d, _, kept) =
            derive_kept(&mut txn, snap, &self.cfg, &self.graphs, &self.opts, true).unwrap();
        let derived = derived_of(&d);
        drop(d);
        let reason = match &kept {
            Some(_) => None,
            None => Some(
                program(&snap_all(txn.base()), &self.cfg, &self.graphs)
                    .unwrap()
                    .plan
                    .reason
                    .clone()
                    .unwrap_or_default(),
            ),
        };
        Self::commit(txn, &derived);
        self.kept = kept;
        reason
    }

    /// Replace the test's inferred graph with `derived` and commit.
    fn commit(mut txn: WriteTxn<'_>, derived: &[[u64; 3]]) {
        let g = txn
            .intern(&Term::NamedNode(NamedNode::new_unchecked(INFERRED)))
            .unwrap();
        let old = triples_of(txn.base(), g);
        for t in old {
            txn.delete([Id(t[0]), Id(t[1]), Id(t[2]), g]).unwrap();
        }
        for t in derived {
            txn.insert([Id(t[0]), Id(t[1]), Id(t[2]), g]).unwrap();
        }
        txn.commit().unwrap();
    }

    fn update(&self, u: &str) {
        let text = format!(
            "PREFIX ex: <http://ex.org/>
             PREFIX sh: <http://www.w3.org/ns/shacl#>
             PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
             PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             {u}"
        );
        sparkles_core::sparql::update::update(&self.store, &text, &QueryOptions::default())
            .unwrap();
    }

    /// The changes of the input graphs from `old` to `new`.
    fn changes(&self, old: &Snapshot, new: &Snapshot) -> BaseChanges {
        let mut a = FxHashSet::default();
        let mut b = FxHashSet::default();
        for &g in &self.graphs {
            a.extend(triples_of(old, g));
            b.extend(triples_of(new, g));
        }
        let mut c = BaseChanges {
            added: b.difference(&a).copied().collect(),
            removed: a.difference(&b).copied().collect(),
        };
        c.added.sort_unstable();
        c.removed.sort_unstable();
        c
    }

    /// The canonical state of a full run now, without committing it.
    fn full_now(&self) -> Vec<String> {
        let mut txn = self.store.write();
        let snap = txn.base().clone();
        let (d, _, _) =
            derive_kept(&mut txn, snap, &self.cfg, &self.graphs, &self.opts, false).unwrap();
        let derived = derived_of(&d);
        let out = canonical(txn.base(), &self.graphs, &derived);
        drop(d);
        txn.discard_terms().unwrap();
        out
    }

    /// Apply the update `u`, maintain the inferences (or run in full when the run falls
    /// back), and check them against a full run.
    fn step(&mut self, u: &str) -> Ran {
        self.update(u);
        let kept = self.kept.take().expect("a kept state");
        let mut txn = self.store.write();
        let snap = txn.base().clone();
        let changes = self.changes(&kept.snap, &snap);
        let r = maintain(
            &mut txn,
            snap,
            kept,
            &self.cfg,
            &self.graphs,
            &changes,
            &self.opts,
        )
        .unwrap();
        match r {
            Ok((d, _, kept)) => {
                let derived = derived_of(&d);
                let got = canonical(txn.base(), &self.graphs, &derived);
                drop(d);
                Self::commit(txn, &derived);
                self.kept = Some(kept);
                let want = self.full_now();
                assert_eq!(got, want, "after `{u}` the maintained run differs");
                Ran::Maintained
            }
            Err(Fallback(reason)) => {
                txn.discard_terms().unwrap();
                drop(txn);
                assert_eq!(self.full_and_keep(), None, "the rules are maintainable");
                Ran::Fallback(reason)
            }
        }
    }

    /// The inferred triples the state keeps, as N-Triples.
    fn inferred(&self) -> Vec<String> {
        let snap = snap_all(&self.store.snapshot());
        let kept = self.kept.as_ref().unwrap();
        let mut v: Vec<String> = kept
            .inferred()
            .filter(|t| {
                !self
                    .graphs
                    .iter()
                    .any(|&g| snap.contains(&[Id(t[0]), Id(t[1]), Id(t[2]), g]).unwrap())
            })
            .map(|t| triple(&snap, t).to_string())
            .collect();
        v.sort();
        v
    }
}

fn fixpoint() -> ShaclAf {
    ShaclAf::default()
}

fn one_pass() -> ShaclAf {
    ShaclAf {
        one_pass: true,
        ..ShaclAf::default()
    }
}

const TYPES: &str = "
ex:PersonShape a sh:NodeShape ;
    sh:targetClass ex:Person ;
    sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate rdf:type ; sh:object ex:Agent ] .
ex:AgentShape a sh:NodeShape ;
    sh:targetClass ex:Agent ;
    sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:isAgent ; sh:object true ] .
ex:Student rdfs:subClassOf ex:Person .
";

#[test]
fn triple_rules_follow_inserts_and_deletes() {
    let mut h = Harness::new(&format!("{TYPES} ex:a a ex:Person ."), fixpoint());
    assert_eq!(h.inferred().len(), 2);
    assert_eq!(h.step("INSERT DATA { ex:b a ex:Person }"), Ran::Maintained);
    assert_eq!(h.inferred().len(), 4);
    assert_eq!(h.step("INSERT DATA { ex:c a ex:Student }"), Ran::Maintained);
    assert_eq!(h.inferred().len(), 6);
    assert_eq!(h.step("DELETE DATA { ex:a a ex:Person }"), Ran::Maintained);
    assert_eq!(h.inferred().len(), 4);
    // an inferred type that is also stated stays inferred by the rule, not written
    assert_eq!(h.step("INSERT DATA { ex:b a ex:Agent }"), Ran::Maintained);
    assert_eq!(h.inferred().len(), 3);
    assert_eq!(h.step("DELETE DATA { ex:b a ex:Person }"), Ran::Maintained);
    assert_eq!(h.inferred().len(), 3);
    assert_eq!(h.step("DELETE DATA { ex:b a ex:Agent }"), Ran::Maintained);
    assert_eq!(h.inferred().len(), 2);
    // a change that touches no focus node changes nothing
    assert_eq!(
        h.step("INSERT DATA { ex:z ex:label \"z\" }"),
        Ran::Maintained
    );
    assert_eq!(h.inferred().len(), 2);
}

#[test]
fn one_pass_groups_do_not_see_their_own_inferences() {
    let mut h = Harness::new(&format!("{TYPES} ex:a a ex:Person ."), one_pass());
    // one pass: the agent rule does not see the person rule's type
    assert_eq!(h.inferred().len(), 1);
    assert_eq!(h.step("INSERT DATA { ex:b a ex:Person }"), Ran::Maintained);
    assert_eq!(h.step("INSERT DATA { ex:b a ex:Agent }"), Ran::Maintained);
    assert_eq!(h.step("DELETE DATA { ex:a a ex:Person }"), Ran::Maintained);
    // the stated type of ex:b is not written as inferred, its ex:isAgent is
    assert_eq!(
        h.inferred(),
        [
            "<http://ex.org/b> <http://ex.org/isAgent> \"true\"^^<http://www.w3.org/2001/XMLSchema#boolean>"
        ]
    );
}

const PROOFS: &str = "
ex:ParentProofShape a sh:NodeShape ;
    sh:targetSubjectsOf ex:parent ;
    sh:rule [ a sh:SPARQLRule ; sh:construct '''
        PREFIX ex: <http://ex.org/>
        CONSTRUCT { ?p ex:hasChild $this } WHERE { $this ex:parent ?p }''' ] .
ex:ChildShape a sh:NodeShape ;
    sh:targetSubjectsOf ex:child ;
    sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:hasChild ;
        sh:object [ sh:path ex:child ] ] .
";

#[test]
fn deleting_one_of_two_proofs_keeps_the_triple() {
    for cfg in [fixpoint(), one_pass()] {
        let mut h = Harness::new(
            &format!("{PROOFS} ex:a ex:parent ex:b . ex:b ex:child ex:a ."),
            cfg,
        );
        assert_eq!(
            h.inferred(),
            ["<http://ex.org/b> <http://ex.org/hasChild> <http://ex.org/a>"]
        );
        assert_eq!(
            h.step("DELETE DATA { ex:a ex:parent ex:b }"),
            Ran::Maintained
        );
        assert_eq!(h.inferred().len(), 1, "the other proof keeps the triple");
        assert_eq!(
            h.step("INSERT DATA { ex:a ex:parent ex:b }"),
            Ran::Maintained
        );
        assert_eq!(
            h.step("DELETE DATA { ex:b ex:child ex:a }"),
            Ran::Maintained
        );
        assert_eq!(h.inferred().len(), 1, "the first proof keeps the triple");
        assert_eq!(
            h.step("DELETE DATA { ex:a ex:parent ex:b }"),
            Ran::Maintained
        );
        assert!(h.inferred().is_empty(), "the last proof is gone");
    }
}

/// The transitive closure of `ex:parent` as `ex:ancestor`, by rules anchored at the
/// middle node, which read what they infer.
const ANCESTORS: &str = "
ex:ParentShape a sh:NodeShape ;
    sh:targetSubjectsOf ex:parent ;
    sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:ancestor ;
        sh:object [ sh:path ex:parent ] ] .
ex:MiddleShape a sh:NodeShape ;
    sh:targetObjectsOf ex:ancestor ;
    sh:rule [ a sh:SPARQLRule ; sh:construct '''
        PREFIX ex: <http://ex.org/>
        CONSTRUCT { ?c ex:ancestor ?a }
        WHERE { ?c ex:ancestor $this . $this ex:ancestor ?a }''' ] .
";

#[test]
fn recursive_rules_delete_cycles_without_other_support() {
    let mut h = Harness::new(
        &format!("{ANCESTORS} ex:a ex:parent ex:b . ex:b ex:parent ex:c . ex:c ex:parent ex:a ."),
        fixpoint(),
    );
    assert_eq!(h.inferred().len(), 9);
    // the cycle supports itself only through the deleted edge
    assert_eq!(
        h.step("DELETE DATA { ex:c ex:parent ex:a }"),
        Ran::Maintained
    );
    assert_eq!(h.inferred().len(), 3);
    assert_eq!(
        h.step("INSERT DATA { ex:c ex:parent ex:d . ex:d ex:parent ex:a }"),
        Ran::Maintained
    );
    assert_eq!(h.inferred().len(), 16);
    assert_eq!(
        h.step("DELETE DATA { ex:b ex:parent ex:c }"),
        Ran::Maintained
    );
    assert_eq!(
        h.step("INSERT DATA { ex:b ex:parent ex:c } ; DELETE DATA { ex:d ex:parent ex:a }"),
        Ran::Maintained
    );
    assert_eq!(h.step("DELETE WHERE { ?x ex:parent ?y }"), Ran::Maintained);
    assert!(h.inferred().is_empty());
}

const BLANKS: &str = "
ex:CityShape a sh:NodeShape ;
    sh:targetSubjectsOf ex:city ;
    sh:rule [ a sh:SPARQLRule ; sh:construct '''
        PREFIX ex: <http://ex.org/>
        CONSTRUCT { $this ex:address _:a . _:a ex:inCity ?c . _:a a ex:Address }
        WHERE { $this ex:city ?c }''' ] .
ex:AddressShape a sh:NodeShape ;
    sh:targetClass ex:Address ;
    sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:checked ;
        sh:object [ sh:path ex:inCity ] ] .
";

#[test]
fn generated_blank_nodes_are_kept_and_removed_with_their_solutions() {
    let mut h = Harness::new(&format!("{BLANKS} ex:a ex:city \"Paris\" ."), fixpoint());
    assert_eq!(h.inferred().len(), 4);
    assert_eq!(
        h.step("INSERT DATA { ex:a ex:city \"Lyon\" }"),
        Ran::Maintained
    );
    assert_eq!(h.inferred().len(), 8);
    let before = h.inferred();
    // an unrelated change keeps the blank nodes the rules made
    assert_eq!(
        h.step("INSERT DATA { ex:z ex:label \"z\" }"),
        Ran::Maintained
    );
    assert_eq!(h.inferred(), before);
    assert_eq!(
        h.step("DELETE DATA { ex:a ex:city \"Paris\" }"),
        Ran::Maintained
    );
    assert_eq!(h.inferred().len(), 4);
    assert_eq!(
        h.step("INSERT DATA { ex:b ex:city \"Paris\" }"),
        Ran::Maintained
    );
    assert_eq!(h.step("DELETE WHERE { ?x ex:city ?y }"), Ran::Maintained);
    assert!(h.inferred().is_empty());
}

const ORDERED: &str = "
ex:FirstShape a sh:NodeShape ;
    sh:targetClass ex:Person ;
    sh:rule [ a sh:TripleRule ; sh:order 1 ; sh:subject sh:this ; sh:predicate rdf:type ;
        sh:object ex:Agent ] .
ex:SecondShape a sh:NodeShape ;
    sh:targetClass ex:Agent ;
    sh:rule [ a sh:TripleRule ; sh:order 2 ; sh:subject sh:this ; sh:predicate ex:status ;
        sh:object ex:Active ] .
ex:ThirdShape a sh:NodeShape ;
    sh:targetClass ex:Agent ;
    sh:rule [ a sh:TripleRule ; sh:order 0 ; sh:subject sh:this ; sh:predicate ex:early ;
        sh:object true ] .
";

#[test]
fn rule_order_groups_see_only_earlier_groups() {
    for cfg in [fixpoint(), one_pass()] {
        let mut h = Harness::new(&format!("{ORDERED} ex:a a ex:Person ."), cfg.clone());
        // order 0 runs before the type is inferred
        assert_eq!(h.inferred().len(), 2);
        assert_eq!(h.step("INSERT DATA { ex:b a ex:Agent }"), Ran::Maintained);
        assert_eq!(h.inferred().len(), 4);
        assert_eq!(h.step("INSERT DATA { ex:b a ex:Person }"), Ran::Maintained);
        assert_eq!(h.step("DELETE DATA { ex:b a ex:Agent }"), Ran::Maintained);
        assert_eq!(h.step("DELETE DATA { ex:a a ex:Person }"), Ran::Maintained);
        // changing a rule's order changes the shapes: the run falls back and keeps the
        // new state
        let ran = h.step(
            "DELETE { ?r sh:order 0 } INSERT { ?r sh:order 3 }
             WHERE { ex:ThirdShape sh:rule ?r . ?r sh:order 0 }",
        );
        assert_eq!(ran, Ran::Fallback("the shapes changed".into()));
        assert_eq!(h.step("INSERT DATA { ex:c a ex:Agent }"), Ran::Maintained);
        assert_eq!(h.step("DELETE DATA { ex:c a ex:Agent }"), Ran::Maintained);
    }
}

#[test]
fn schema_mutations_fall_back() {
    let mut h = Harness::new(&format!("{TYPES} ex:a a ex:Person ."), fixpoint());
    assert_eq!(
        h.step("INSERT DATA { ex:PersonShape sh:targetClass ex:Robot }"),
        Ran::Fallback("the shapes changed".into())
    );
    assert_eq!(h.step("INSERT DATA { ex:r a ex:Robot }"), Ran::Maintained);
    assert_eq!(h.inferred().len(), 4);
    assert_eq!(
        h.step("INSERT DATA { ex:Robot rdfs:subClassOf ex:Agent }"),
        Ran::Fallback("the class hierarchy changed".into())
    );
    // a new shape typed as one
    assert_eq!(
        h.step("INSERT DATA { ex:New a sh:NodeShape }"),
        Ran::Fallback("the shapes changed".into())
    );
    assert_eq!(h.step("DELETE DATA { ex:r a ex:Robot }"), Ran::Maintained);
}

#[test]
fn separate_shapes_graph_changes_fall_back() {
    let store_ttl = "ex:a a ex:Person .";
    let cfg = ShaclAf {
        shapes: vec!["http://ex.org/shapes".into()],
        ..ShaclAf::default()
    };
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            format!("{PREFIXES}{store_ttl}").into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    store
        .load(&[Source::from_bytes(
            format!("{PREFIXES}{TYPES}").into_bytes(),
            RdfFormat::Turtle,
            Some(NamedNode::new_unchecked("http://ex.org/shapes")),
        )])
        .unwrap();
    let mut h = Harness {
        store,
        cfg,
        graphs: vec![Id::DEFAULT_GRAPH],
        kept: None,
        opts: ReasonOptions::default(),
    };
    assert_eq!(h.full_and_keep(), None);
    assert_eq!(h.step("INSERT DATA { ex:b a ex:Person }"), Ran::Maintained);
    assert_eq!(
        h.step(
            "INSERT DATA { GRAPH <http://ex.org/shapes> { ex:AgentShape sh:targetClass ex:Robot } }"
        ),
        Ran::Fallback("the shapes changed".into())
    );
    assert_eq!(h.step("INSERT DATA { ex:r a ex:Robot }"), Ran::Maintained);
}

#[test]
fn conditions_and_non_monotone_rules_outside_recursion_are_maintained() {
    let ttl = "
    ex:Single a sh:NodeShape ; sh:property [ sh:path ex:name ; sh:maxCount 1 ] .
    ex:PersonShape a sh:NodeShape ;
        sh:targetClass ex:Person ;
        sh:rule [ a sh:TripleRule ; sh:condition ex:Single ;
            sh:subject sh:this ; sh:predicate ex:label ; sh:object [ sh:path ex:name ] ] .
    ex:a a ex:Person ; ex:name \"A\" .";
    for cfg in [fixpoint(), one_pass()] {
        let mut h = Harness::new(ttl, cfg);
        assert_eq!(h.inferred().len(), 1);
        assert_eq!(
            h.step("INSERT DATA { ex:a ex:name \"B\" }"),
            Ran::Maintained
        );
        assert!(h.inferred().is_empty());
        assert_eq!(
            h.step("DELETE DATA { ex:a ex:name \"A\" }"),
            Ran::Maintained
        );
        assert_eq!(h.inferred().len(), 1);
    }
}

#[test]
fn unsupported_rules_say_why() {
    let cases = [
        (
            "ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
             sh:rule [ a sh:SPARQLRule ; sh:construct '''
                PREFIX ex: <http://ex.org/>
                CONSTRUCT { $this a ex:Lonely }
                WHERE { $this a ex:Person FILTER NOT EXISTS { $this ex:friend ?f } }''' ] .",
            "EXISTS",
        ),
        (
            "ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
             sh:rule [ a sh:SPARQLRule ; sh:construct '''
                PREFIX ex: <http://ex.org/>
                CONSTRUCT { $this ex:friends ?n }
                WHERE { SELECT $this (COUNT(?f) AS ?n) WHERE { $this ex:friend ?f } GROUP BY $this }''' ] .",
            "a subquery",
        ),
        (
            "ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
             sh:rule [ a sh:SPARQLRule ; sh:construct '''
                PREFIX ex: <http://ex.org/>
                CONSTRUCT { $this ex:grandparent ?g }
                WHERE { $this ex:parent ?p . ?p ex:parent ?g }''' ] .",
            "does not have $this",
        ),
        (
            "ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
             sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:gp ;
                sh:object [ sh:path ( ex:parent ex:parent ) ] ] .",
            "reads beyond the edges",
        ),
        (
            "ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
             sh:rule [ a sh:TripleRule ; sh:condition [ sh:property [ sh:path ex:friend ; sh:class ex:Person ] ] ;
                sh:subject sh:this ; sh:predicate ex:social ; sh:object true ] .",
            "ClassConstraintComponent",
        ),
        (
            // a rule that reads what it infers and is not monotonic
            "ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
             sh:rule [ a sh:TripleRule ; sh:condition [ sh:property [ sh:path ex:tag ; sh:maxCount 1 ] ] ;
                sh:subject sh:this ; sh:predicate ex:tag ; sh:object ex:Single ] .",
            "not monotonic",
        ),
    ];
    for (ttl, why) in cases {
        let mut h = Harness::new(
            &format!("{ttl} ex:a a ex:Person ; ex:parent ex:b ."),
            fixpoint(),
        );
        assert!(h.kept.is_none(), "{ttl}");
        let reason = h.full_and_keep().unwrap();
        assert!(reason.contains(why), "{reason} does not say {why}");
    }
    // the same non-monotonic rule run once per group does not read what it infers
    let mut h = Harness::new(
        "ex:S a sh:NodeShape ; sh:targetClass ex:Person ;
         sh:rule [ a sh:TripleRule ; sh:condition [ sh:property [ sh:path ex:tag ; sh:maxCount 1 ] ] ;
            sh:subject sh:this ; sh:predicate ex:tag ; sh:object ex:Single ] .
         ex:a a ex:Person .",
        one_pass(),
    );
    assert!(h.kept.is_some());
    assert_eq!(
        h.step("INSERT DATA { ex:b a ex:Person ; ex:tag 1, 2 }"),
        Ran::Maintained
    );
    assert_eq!(h.step("DELETE DATA { ex:b ex:tag 1 }"), Ran::Maintained);
}

/// A small deterministic generator.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
}

#[test]
fn random_histories_match_full_runs() {
    let rules = format!(
        "{ANCESTORS}{BLANKS}{PROOFS}
        ex:Rooted a sh:NodeShape ; sh:targetSubjectsOf ex:ancestor ;
            sh:rule [ a sh:TripleRule ; sh:order 1 ; sh:subject sh:this ; sh:predicate ex:city ;
                sh:object [ sh:path ex:home ] ] .
        ex:Late a sh:NodeShape ; sh:targetClass ex:Address ;
            sh:rule [ a sh:TripleRule ; sh:order 2 ;
                sh:condition [ sh:property [ sh:path ex:inCity ; sh:maxCount 1 ] ] ;
                sh:subject sh:this ; sh:predicate ex:single ; sh:object true ] ."
    );
    for (seed, cfg) in [
        (1u64, fixpoint()),
        (2, fixpoint()),
        (3, one_pass()),
        (4, fixpoint()),
    ] {
        let mut rng = Lcg(seed);
        let mut h = Harness::new(&format!("{rules} ex:n0 ex:parent ex:n1 ."), cfg);
        for _ in 0..40 {
            let mut ops = Vec::new();
            for _ in 0..1 + rng.next(3) {
                let a = rng.next(6);
                let b = rng.next(6);
                let (p, o) = match rng.next(4) {
                    0 | 1 => ("parent", format!("ex:n{b}")),
                    2 => ("child", format!("ex:n{b}")),
                    _ => ("home", format!("\"c{b}\"")),
                };
                let op = if rng.next(3) == 0 { "DELETE" } else { "INSERT" };
                ops.push(format!("{op} DATA {{ ex:n{a} ex:{p} {o} }}"));
            }
            let ran = h.step(&ops.join(" ; "));
            assert_eq!(ran, Ran::Maintained, "{ops:?}");
        }
    }
}
