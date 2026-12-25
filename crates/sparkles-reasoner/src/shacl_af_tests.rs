//! Differential tests of maintained `shacl-af` runs: after every change of the data, the
//! inferences a maintained run keeps must equal those of a full run over the same state,
//! up to the names of the blank nodes the rules make.

use super::*;
use oxrdf::graph::CanonicalizationAlgorithm;
use oxrdf::{Graph, NamedNode, NamedOrBlankNode, Triple};
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::QueryOptions;
use sparkles_core::store::Chunk;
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
            reset: false,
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
            Ok((d, _, kept, _)) => {
                // a maintained run builds no derived tier: the inferred triples are
                // those the state infers and the input graphs do not hold
                assert_eq!(d.graph.derived_len(), 0, "after `{u}`");
                let all = snap_all(txn.base());
                let mut derived: Vec<[u64; 3]> = kept
                    .inferred()
                    .filter(|t| {
                        !self
                            .graphs
                            .iter()
                            .any(|&g| all.contains(&[Id(t[0]), Id(t[1]), Id(t[2]), g]).unwrap())
                    })
                    .copied()
                    .collect();
                derived.sort_unstable();
                assert_eq!(kept.derived, derived.len(), "after `{u}`: the count");
                let got = canonical(txn.base(), &self.graphs, &derived);
                drop(d);
                Self::commit(txn, &derived);
                self.kept = Some(kept);
                let want = self.full_now();
                assert_eq!(got, want, "after `{u}` the maintained run differs");
                Ran::Maintained
            }
            Err(Fallback(reason, _)) => {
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
        // changing a rule's order changes the shapes: the run installs the
        // new state
        let ran = h.step(
            "DELETE { ?r sh:order 0 } INSERT { ?r sh:order 3 }
             WHERE { ex:ThirdShape sh:rule ?r . ?r sh:order 0 }",
        );
        assert_eq!(ran, Ran::Maintained);
        assert_eq!(h.step("INSERT DATA { ex:c a ex:Agent }"), Ran::Maintained);
        assert_eq!(h.step("DELETE DATA { ex:c a ex:Agent }"), Ran::Maintained);
    }
}

#[test]
fn schema_mutations_are_maintained() {
    let mut h = Harness::new(&format!("{TYPES} ex:a a ex:Person ."), fixpoint());
    assert_eq!(
        h.step("INSERT DATA { ex:PersonShape sh:targetClass ex:Robot }"),
        Ran::Maintained
    );
    assert_eq!(h.step("INSERT DATA { ex:r a ex:Robot }"), Ran::Maintained);
    assert_eq!(h.inferred().len(), 4);
    assert_eq!(
        h.step("INSERT DATA { ex:Robot rdfs:subClassOf ex:Agent }"),
        Ran::Maintained
    );
    // a new shape typed as one
    assert_eq!(
        h.step("INSERT DATA { ex:New a sh:NodeShape }"),
        Ran::Maintained
    );
    assert_eq!(h.step("DELETE DATA { ex:r a ex:Robot }"), Ran::Maintained);
}

#[test]
fn separate_shapes_graph_changes_are_maintained() {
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
        Ran::Maintained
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
fn broad_reads_and_nonmonotone_orders_match_full_histories() {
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
        for change in [
            "INSERT DATA { ex:b ex:parent ex:c . ex:a ex:friend ex:b ; ex:tag 1 }",
            "DELETE DATA { ex:a ex:tag 1 } ; INSERT DATA { ex:b a ex:Person }",
            "DELETE DATA { ex:b ex:parent ex:c . ex:a ex:friend ex:b }",
        ] {
            assert_eq!(h.step(change), Ran::Maintained, "{why}");
        }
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

/// A rule whose query calls a property function reads the cells of a list beyond the
/// edges of its focus node, so the order replays.
#[test]
fn property_functions_are_maintained() {
    let ttl = "ex:S a sh:NodeShape ; sh:targetNode ex:head ;
         sh:rule [ a sh:SPARQLRule ; sh:construct '''
            PREFIX ex: <http://ex.org/>
            PREFIX list: <http://jena.apache.org/ARQ/list#>
            CONSTRUCT { $this ex:has ?v } WHERE { $this list:member ?v }''' ] .
         ex:head rdf:first ex:x ; rdf:rest ex:cell2 . ex:cell2 rdf:first ex:y ; rdf:rest rdf:nil .";
    let mut h = Harness::new(ttl, fixpoint());
    assert_eq!(
        h.step("DELETE DATA { ex:cell2 rdf:first ex:y } ; INSERT DATA { ex:cell2 rdf:first ex:z }"),
        Ran::Maintained
    );
}

/// A group of rules of one order that infers a subclass and reads the class hierarchy
/// sees that subclass at nodes no changed edge touches, so the order replays.
#[test]
fn subclass_feedback_within_a_group_is_maintained() {
    let ttl = "ex:S1 a sh:NodeShape ; sh:targetNode ex:Child ;
         sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate rdfs:subClassOf ;
            sh:object ex:Parent ] .
         ex:S2 a sh:NodeShape ; sh:targetClass ex:Parent ;
         sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:isParent ;
            sh:object true ] .
         ex:old a ex:Child .";
    let mut h = Harness::new(ttl, fixpoint());
    assert_eq!(h.step("INSERT DATA { ex:new a ex:Child }"), Ran::Maintained);
    // one pass: the rules do not see each other's inferences, and are maintained
    let mut h = Harness::new(ttl, one_pass());
    assert!(h.kept.is_some());
    assert_eq!(h.step("INSERT DATA { ex:new a ex:Child }"), Ran::Maintained);
}

/// A named RDF list the shapes read, here the values of `sh:in`, belongs to the shapes,
/// and a change to a cell invalidates the program.
#[test]
fn named_lists_of_the_shapes_are_maintained() {
    let ttl = "ex:Allowed a sh:NodeShape ;
             sh:property [ sh:path ex:color ; sh:in ex:allowed ] .
         ex:allowed rdf:first ex:red ; rdf:rest ex:allowed2 .
         ex:allowed2 rdf:first ex:green ; rdf:rest rdf:nil .
         ex:S a sh:NodeShape ; sh:targetClass ex:Thing ;
         sh:rule [ a sh:TripleRule ; sh:condition ex:Allowed ;
            sh:subject sh:this ; sh:predicate ex:ok ; sh:object true ] .
         ex:a a ex:Thing ; ex:color ex:red .
         ex:b a ex:Thing ; ex:color ex:blue .
         ex:c a ex:Thing ; ex:color ex:green .";
    let mut h = Harness::new(ttl, fixpoint());
    assert!(h.kept.is_some());
    assert_eq!(h.inferred().len(), 2);
    assert_eq!(
        h.step(
            "DELETE DATA { ex:allowed rdf:first ex:red } ;
             INSERT DATA { ex:allowed rdf:first ex:blue }"
        ),
        Ran::Maintained
    );
    assert_eq!(h.inferred().len(), 2);
    // a cell after the head
    assert_eq!(
        h.step(
            "DELETE DATA { ex:allowed2 rdf:first ex:green } ;
             INSERT DATA { ex:allowed2 rdf:first ex:red }"
        ),
        Ran::Maintained
    );
    assert_eq!(h.inferred().len(), 2);
    assert_eq!(
        h.step("INSERT DATA { ex:d a ex:Thing ; ex:color ex:red }"),
        Ran::Maintained
    );
    assert_eq!(h.inferred().len(), 3);
}

/// `rdfs:subPropertyOf` can make a property a SPIN rule property, so a change invalidates the program
/// when the shapes are read from the input graphs.
#[test]
fn sub_property_changes_are_maintained() {
    let mut h = Harness::new(&format!("{TYPES} ex:a a ex:Person ."), fixpoint());
    assert_eq!(
        h.step("INSERT DATA { ex:customRule rdfs:subPropertyOf ex:otherRule }"),
        Ran::Maintained
    );
    assert_eq!(h.step("INSERT DATA { ex:b a ex:Person }"), Ran::Maintained);
}

/// An input triple that names a blank node the rules made, here a copy of the inferred
/// graph, requires new labels: a full run names its blank nodes afresh.
#[test]
fn input_triples_naming_generated_blank_nodes_are_maintained() {
    let mut h = Harness::new(&format!("{BLANKS} ex:a ex:city \"Paris\" ."), fixpoint());
    assert_eq!(h.inferred().len(), 4);
    assert_eq!(
        h.step(&format!(
            "INSERT {{ ?s ?p ?o }} WHERE {{ GRAPH <{INFERRED}> {{ ?s ?p ?o }} }}"
        )),
        Ran::Maintained
    );
    assert_eq!(
        h.step("INSERT DATA { ex:b ex:city \"Lyon\" }"),
        Ran::Maintained
    );
}

/// The proof tables of every group a full run keeps are charged while the run goes on:
/// many groups whose focus nodes all infer one triple pass a memory bound that the same
/// run without the state fits.
#[test]
fn proof_tables_of_every_group_are_charged() {
    let mut ttl = String::new();
    for i in 0..24 {
        ttl.push_str(&format!(
            "ex:S{i} a sh:NodeShape ; sh:targetClass ex:Person ;
             sh:rule [ a sh:TripleRule ; sh:order {i} ; sh:subject ex:x ; sh:predicate ex:p ;
                sh:object ex:y ] .\n"
        ));
    }
    for n in 0..400 {
        ttl.push_str(&format!("ex:n{n} a ex:Person .\n"));
    }
    let store = Store::in_memory(StoreOptions::default());
    store
        .load(&[Source::from_bytes(
            format!("{PREFIXES}{ttl}").into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let cfg = one_pass();
    let graphs = vec![Id::DEFAULT_GRAPH];
    let proofs = 24 * 400 * size_of::<[u64; 3]>();
    let run = |keep: bool, opts: &ReasonOptions| -> Result<usize> {
        let mut txn = store.write();
        let snap = txn.base().clone();
        let r = derive_kept(&mut txn, snap, &cfg, &graphs, opts, keep);
        txn.discard_terms().unwrap();
        let (d, _, k) = r?;
        assert_eq!(d.graph.derived_len(), 1);
        if keep {
            let k = k.expect("kept");
            // the state stays charged to the run until a cache admits it
            assert!(k.held.as_ref().is_some_and(|h| h.bytes() >= k.heap_bytes()));
            assert!(k.heap_bytes() > proofs);
        }
        Ok(d.budget.peak())
    };
    let plain = run(false, &ReasonOptions::default()).unwrap();
    let kept = run(true, &ReasonOptions::default()).unwrap();
    assert!(kept > plain + proofs, "{kept} against {plain}");
    let opts = ReasonOptions {
        max_memory: Some(plain + proofs / 2),
        ..ReasonOptions::default()
    };
    run(false, &opts).expect("the run without the state fits");
    let err = run(true, &opts).expect_err("the kept proof tables pass the bound");
    assert!(
        crate::budget::BudgetFailure::from_anyhow(&err).is_some()
            || err
                .downcast_ref::<crate::budget::MemoryExceeded>()
                .is_some(),
        "{err:#}"
    );
}

/// The retained charge of a kept state holds the parsed shapes, which grow with the
/// shapes graph whatever the rules infer.
#[test]
fn retained_charge_holds_the_parsed_shapes() {
    let small = Harness::new(&format!("{TYPES} ex:a a ex:Person ."), fixpoint());
    let mut big = format!("{TYPES} ex:a a ex:Person .\n");
    for i in 0..2000 {
        big.push_str(&format!(
            "ex:Unused{i} a sh:NodeShape ; sh:targetClass ex:Other{i} ;
               sh:property [ sh:path ex:p{i} ; sh:minCount 1 ;
                 sh:message \"a long message that the shapes graph holds for shape {i}\" ] .\n"
        ));
    }
    let big = Harness::new(&big, fixpoint());
    let (s, b) = (small.kept.as_ref().unwrap(), big.kept.as_ref().unwrap());
    assert_eq!(s.inferred_len(), b.inferred_len());
    assert!(
        b.program.heap_bytes() > 2000 * 200,
        "{}",
        b.program.heap_bytes()
    );
    assert!(
        b.heap_bytes() > s.heap_bytes() + 2000 * 200,
        "{} against {}",
        b.heap_bytes(),
        s.heap_bytes()
    );
}

/// The deletions of a group that reads what it infers stop at their visit and memory
/// bounds with the typed reason and the work they did.
#[test]
fn deletion_bounds_stop_maintenance() {
    for (bounds, visits) in [
        (
            DeletionBounds {
                visits: Some(0),
                held_bytes: None,
            },
            true,
        ),
        (
            DeletionBounds {
                visits: None,
                held_bytes: Some(0),
            },
            false,
        ),
    ] {
        let mut h = Harness::new(
            &format!("{ANCESTORS} ex:a ex:parent ex:b . ex:b ex:parent ex:c ."),
            fixpoint(),
        );
        h.update("DELETE DATA { ex:a ex:parent ex:b }");
        let kept = h.kept.take().unwrap();
        let mut txn = h.store.write();
        let snap = txn.base().clone();
        let mut changes = h.changes(&kept.snap, &snap);
        assert!(
            check(
                &kept,
                &snap,
                &h.cfg,
                &h.graphs,
                &mut changes,
                &h.opts,
                &Budget::new(None)
            )
            .unwrap()
            .is_none()
        );
        let mut work = DeletionWork::default();
        let r = maintain_checked(
            &mut txn, snap, kept, &h.cfg, &h.graphs, &changes, &h.opts, bounds, None, &mut work,
        )
        .unwrap();
        let Err(Fallback(_, Some(reason))) = r else {
            panic!("the deletion passes its bound");
        };
        // the caller keeps the work of a deletion that falls back
        assert!(work.visit_limit.is_some(), "{work:?}");
        if let Some(v) = bounds.visits {
            assert_eq!(work.visit_limit, Some(v));
        }
        if !visits {
            // the scratch is refused before it is made: the walk visits nothing
            assert_eq!(work.held_limit_bytes, Some(0));
            assert_eq!(work.visits, 0, "{work:?}");
            assert!(work.peak_held_bytes > 0, "{work:?}");
        }
        if visits {
            assert!(
                matches!(
                    reason,
                    FallbackReason::VisitBoundExceeded {
                        visited,
                        limit: 0,
                        estimated: false
                    } if visited > 0
                ),
                "{reason:?}"
            );
        } else {
            assert!(
                matches!(
                    reason,
                    FallbackReason::MemoryBoundExceeded { limit_bytes: 0, .. }
                ),
                "{reason:?}"
            );
        }
        txn.discard_terms().unwrap();
    }
    // the default bounds maintain the same deletion
    let mut h = Harness::new(
        &format!("{ANCESTORS} ex:a ex:parent ex:b . ex:b ex:parent ex:c ."),
        fixpoint(),
    );
    assert_eq!(
        h.step("DELETE DATA { ex:a ex:parent ex:b }"),
        Ran::Maintained
    );
}

/// A SPARQL rule that reads a GeoSPARQL metric property requires replay: with query
/// rewriting the property is computed from the serialization of a separate geometry
/// node, so a change of that node's WKT changes the rule's answer at the feature.
#[test]
fn metric_properties_are_maintained() {
    let ttl = r#"ex:S a sh:NodeShape ; sh:targetClass ex:Feature ;
         sh:rule [ a sh:SPARQLRule ; sh:construct '''
            PREFIX ex: <http://ex.org/>
            PREFIX geo: <http://www.opengis.net/ont/geosparql#>
            CONSTRUCT { $this ex:len ?len } WHERE { $this geo:hasMetricLength ?len }''' ] .
         ex:f a ex:Feature ;
            <http://www.opengis.net/ont/geosparql#hasGeometry> ex:g .
         ex:g <http://www.opengis.net/ont/geosparql#asWKT>
            "LINESTRING(0 0, 0 1)"^^<http://www.opengis.net/ont/geosparql#wktLiteral> ."#;
    let mut h = Harness::new(ttl, fixpoint());
    let ran = h.step(
        r#"DELETE WHERE { ex:g <http://www.opengis.net/ont/geosparql#asWKT> ?w } ;
         INSERT DATA { ex:g <http://www.opengis.net/ont/geosparql#asWKT>
            "LINESTRING(0 0, 0 2)"^^<http://www.opengis.net/ont/geosparql#wktLiteral> }"#,
    );
    assert_eq!(ran, Ran::Maintained);
}

/// An input triple that names a blank node the rules made only inside a nested RDF 1.2
/// triple term requires new labels, as one that names it directly does: the triple term fixes the
/// node's identity, which a full run does not keep.
#[test]
fn generated_blank_nodes_inside_triple_terms_are_maintained() {
    let mut h = Harness::new(&format!("{BLANKS} ex:a ex:city \"Paris\" ."), fixpoint());
    assert_eq!(h.inferred().len(), 4);
    assert_eq!(
        h.step(&format!(
            "INSERT {{ ex:x ex:says <<( ex:y ex:about <<( ?s ex:address ?o )>> )>> }}
             WHERE {{ GRAPH <{INFERRED}> {{ ?s ex:address ?o }} }}"
        )),
        Ran::Maintained
    );
    assert_eq!(
        h.step("INSERT DATA { ex:b ex:city \"Lyon\" }"),
        Ran::Maintained
    );
    // a triple term of terms the rules did not make is maintained
    assert_eq!(
        h.step("INSERT DATA { ex:x ex:says <<( ex:y ex:about ex:z )>> }"),
        Ran::Maintained
    );
}

/// The parsed shapes charge the strings of the shapes' non-validating characteristics,
/// such as `sh:description` and `sh:name`, on a shape that has no rules, and the copy a
/// strict run maintains shares them.
#[test]
fn retained_charge_holds_shape_descriptions() {
    let small = Harness::new(&format!("{TYPES} ex:a a ex:Person ."), fixpoint());
    let big_text = "d".repeat(1 << 20);
    let big = Harness::new(
        &format!(
            "{TYPES} ex:a a ex:Person .
             ex:Described a sh:NodeShape ; sh:targetClass ex:Nothing ;
                sh:description \"{big_text}\" ; sh:name \"{big_text}\" ."
        ),
        fixpoint(),
    );
    let (s, b) = (small.kept.as_ref().unwrap(), big.kept.as_ref().unwrap());
    assert_eq!(s.inferred_len(), b.inferred_len());
    assert!(
        b.program.heap_bytes() > 2 << 20,
        "{}",
        b.program.heap_bytes()
    );
    assert!(b.heap_bytes() > s.heap_bytes() + (2 << 20));
    let copy = b.duplicate().unwrap();
    assert!(Arc::ptr_eq(&copy.program, &b.program));
    assert!(b.copy_bytes() < 1 << 20, "{}", b.copy_bytes());
    assert!(b.copy_bytes() >= copy.heap_bytes() - copy.program.heap_bytes());
}

/// The copy of a kept state is admitted by an estimate that covers what the copy holds.
#[test]
fn copy_bytes_cover_the_copy() {
    let mut ttl = format!("{ANCESTORS} {BLANKS}");
    for i in 0..200 {
        ttl.push_str(&format!(
            "ex:n{i} ex:parent ex:n{} . ex:n{i} ex:city \"c{i}\" .\n",
            i + 1
        ));
    }
    let h = Harness::new(&ttl, fixpoint());
    let k = h.kept.as_ref().unwrap();
    let copy = k.duplicate().unwrap();
    assert!(k.copy_bytes() >= copy.heap_bytes() - copy.program.heap_bytes());
    assert!(k.copy_bytes() > 200 * size_of::<[u64; 3]>());
}

/// The indexes of the inferred triples beside their table of owners are admitted by an
/// estimate that covers them when every triple has ends that no other triple has.
#[test]
fn index_estimate_covers_disjoint_endpoints() {
    let mut ttl = String::from(
        "ex:S a sh:NodeShape ; sh:targetSubjectsOf ex:p ;
         sh:rule [ a sh:SPARQLRule ; sh:construct '''
            PREFIX ex: <http://ex.org/>
            CONSTRUCT { ?o ex:q $this } WHERE { $this ex:p ?o }''' ] .\n",
    );
    for i in 0..500 {
        ttl.push_str(&format!("ex:s{i} ex:p ex:o{i} .\n"));
    }
    let h = Harness::new(&ttl, fixpoint());
    let k = h.kept.as_ref().unwrap();
    let n = k.inferred_len();
    assert_eq!(n, 500);
    let indexes = table_bytes(k.adj.capacity(), size_of::<(u64, Vec<[u64; 3]>)>())
        + k.adj_bytes
        + table_bytes(k.subclass.capacity(), size_of::<[u64; 3]>());
    assert!(
        Kept::index_estimate(n) >= indexes,
        "{} against {indexes}",
        Kept::index_estimate(n)
    );
}

/// The table of owners is sized by the distinct inferred triples, not by the sum of what
/// each group infers: two groups that infer the same triples make a table for one of
/// them.
#[test]
fn owners_are_sized_by_distinct_triples() {
    let mut ttl = String::new();
    for order in 0..2 {
        ttl.push_str(&format!(
            "ex:S{order} a sh:NodeShape ; sh:targetSubjectsOf ex:p ;
             sh:rule [ a sh:SPARQLRule ; sh:order {order} ; sh:construct '''
                PREFIX ex: <http://ex.org/>
                CONSTRUCT {{ ?o ex:q $this }} WHERE {{ $this ex:p ?o }}''' ] .\n"
        ));
    }
    for i in 0..500 {
        ttl.push_str(&format!("ex:s{i} ex:p ex:o{i} .\n"));
    }
    let h = Harness::new(&ttl, fixpoint());
    let k = h.kept.as_ref().unwrap();
    assert_eq!(k.groups.len(), 2);
    assert!(k.groups.iter().all(|g| g.counts.len() == 500));
    assert_eq!(k.inferred_len(), 500);
    assert!(
        k.owners.capacity() <= crate::budget::table_capacity(500),
        "{}",
        k.owners.capacity()
    );
    assert!(k.held.as_ref().is_some_and(|h| h.bytes() >= k.heap_bytes()));
}

/// The names of the shapes graphs and the input graphs a state keeps are charged, and so
/// is their copy.
#[test]
fn copy_bytes_cover_the_configuration() {
    let h = Harness::new(&format!("{TYPES} ex:a a ex:Person ."), fixpoint());
    let mut k = h.kept.unwrap();
    let before = (k.heap_bytes(), k.copy_bytes());
    k.cfg.shapes.push("s".repeat(1 << 16));
    k.graphs.extend((0..1000).map(Id));
    let added = (1 << 16) + 1000 * size_of::<Id>();
    assert!(k.heap_bytes() >= before.0 + added);
    assert!(k.copy_bytes() >= before.1 + added);
    let copy = k.duplicate().unwrap();
    assert!(k.copy_bytes() >= copy.heap_bytes() - copy.program.heap_bytes());
}

/// The table of the triples whose presence a maintained run changed is part of the
/// state's charge while the run keeps it, and keeps its charge once it is taken out.
#[test]
fn run_wide_changes_are_charged() {
    let mut h = Harness::new(&format!("{ANCESTORS} ex:a ex:parent ex:b ."), fixpoint());
    h.update("DELETE DATA { ex:a ex:parent ex:b } ; INSERT DATA { ex:c ex:parent ex:d . ex:d ex:parent ex:e }");
    let kept = h.kept.take().unwrap();
    let mut txn = h.store.write();
    let snap = txn.base().clone();
    let changes = h.changes(&kept.snap, &snap);
    let (d, _, mut kept, _) = maintain(&mut txn, snap, kept, &h.cfg, &h.graphs, &changes, &h.opts)
        .unwrap()
        .unwrap();
    let cap = kept.changed.as_ref().unwrap().capacity();
    assert!(cap > 0);
    let with = kept.heap_bytes();
    assert!(kept.held.as_ref().unwrap().bytes() >= with);
    let (changed, charge) = kept.take_changed_charged();
    assert!(!changed.is_empty());
    assert_eq!(
        charge.unwrap().bytes(),
        table_bytes(changed.capacity(), CHANGE)
    );
    assert_eq!(kept.heap_bytes() + table_bytes(cap, CHANGE), with);
    drop(d);
    txn.discard_terms().unwrap();
}

/// The schema check of shapes read from the input graphs classifies a changed triple by
/// its predicate first. An added data triple whose object is a large literal or RDF 1.2
/// triple term is not decoded, also under `rdf:type`, where only an IRI object can make
/// the triple schema.
#[test]
fn schema_check_does_not_decode_changed_objects() {
    let mut h = Harness::new(&format!("{ANCESTORS} ex:a ex:parent ex:b ."), fixpoint());
    assert!(h.cfg.shapes.is_empty());
    let big = "x".repeat(1 << 20);
    h.update(&format!(
        "INSERT DATA {{ ex:a ex:note <<( ex:b ex:says \"{big}\" )>> .
                        ex:a rdf:type <<( ex:c ex:says \"{big}\" )>> .
                        ex:a rdf:type \"{big}y\" .
                        ex:a ex:label \"{big}z\" }}"
    ));
    let kept = h.kept.take().unwrap();
    let snap = h.store.snapshot();
    let mut changes = h.changes(&kept.snap, &snap);
    assert_eq!(changes.added.len(), 4);
    let budget = Budget::new(None);
    let (r, _, largest) = crate::alloc_probe::peak_and_largest_of(|| {
        check(
            &kept,
            &snap,
            &h.cfg,
            &h.graphs,
            &mut changes,
            &h.opts,
            &budget,
        )
    });
    assert!(r.unwrap().is_none());
    assert!(
        largest < 1 << 20,
        "the check allocated {largest} bytes at once"
    );
    // a schema triple is still found
    h.kept = Some(kept);
    assert_eq!(
        h.step("INSERT DATA { ex:New a sh:NodeShape }"),
        Ran::Maintained
    );
}

/// The check for generated blank nodes charges the key it rebuilds from the base
/// vocabulary to the budget it is given, which holds the resolved changes, so that the
/// two are admitted together against one limit.
#[test]
fn generated_blank_check_charges_the_given_budget() {
    let mut h = Harness::new(
        &format!("{BLANKS} ex:a ex:city \"Paris\" . ex:x ex:old <<( ex:y ex:about ex:z )>> ."),
        fixpoint(),
    );
    // Put the triple term in the base and keep a derivation on that generation.
    h.store.compact().unwrap();
    h.full_and_keep();
    h.update("INSERT DATA { ex:x ex:says <<( ex:y ex:about ex:z )>> }");
    let kept = h.kept.take().unwrap();
    assert!(!kept.generated.is_empty());
    let snap = h.store.snapshot();
    let mut changes = h.changes(&kept.snap, &snap);
    let term = changes
        .added
        .iter()
        .map(|t| Id(t[2]))
        .find(|&o| snap.generation.is_triple_term(o).unwrap())
        .expect("the added triple term");
    assert_eq!(
        term.tag(),
        sparkles_core::id::Tag::Vocab,
        "the triple term is a key of the base vocabulary"
    );
    const LIMIT: usize = 1 << 20;
    let mut run = |budget: &Arc<Budget>| {
        check(
            &kept,
            &snap,
            &h.cfg,
            &h.graphs,
            &mut changes,
            &h.opts,
            budget,
        )
    };
    assert!(run(&Budget::new(Some(LIMIT))).unwrap().is_none());
    // the same limit, all but a byte of it held by the resolved changes
    let shared = Budget::new(Some(LIMIT));
    let resolved = Held::try_new(&shared, LIMIT - 1).unwrap();
    let e = run(&shared).expect_err("the rebuilt key does not fit beside the changes");
    assert!(format!("{e:#}").contains("memory limit"), "{e:#}");
    drop(resolved);
    assert_eq!(shared.used(), 0);
}

/// The check for generated blank nodes walks the key of a triple term in place: a
/// node the rules made is found as a subject or an object at any depth, and a large
/// literal beside it is never decoded.
#[test]
fn triple_term_keys_name_generated_blank_nodes() {
    use oxrdf::{BlankNode, Literal};
    let made = Id::bnode(0x2a);
    let generated: FxHashSet<u64> = [made.0].into_iter().collect();
    let node = BlankNode::new_unchecked(sparkles_core::id::bnode_label(0x2a));
    let other = BlankNode::new_unchecked(sparkles_core::id::bnode_label(0x2b));
    let p = NamedNode::new_unchecked("http://ex.org/p");
    let big = Literal::new_simple_literal("x".repeat(1 << 16));
    let nest = |s: NamedOrBlankNode, o: Term| Term::Triple(Box::new(Triple::new(s, p.clone(), o)));
    let key = |t: &Term| sparkles_core::id::term_key(t);
    let inner = nest(node.clone().into(), big.clone().into());
    let deep = nest(
        other.clone().into(),
        nest(other.clone().into(), inner.clone()),
    );
    assert!(key_names_generated(&key(&inner), &generated));
    assert!(key_names_generated(&key(&deep), &generated));
    let object = nest(other.clone().into(), node.clone().into());
    assert!(key_names_generated(&key(&object), &generated));
    let none = nest(other.clone().into(), nest(other.into(), big.into()));
    assert!(!key_names_generated(&key(&none), &generated));
    assert!(
        !key_names_generated(b"(\x05", &generated),
        "a malformed key"
    );
}

#[test]
fn replay_rejects_dataset_and_volatile_reads_in_the_compiled_program() {
    let blocked = |ttl: &str| {
        let store = Store::in_memory(StoreOptions::default());
        store
            .load(&[Source::from_bytes(
                format!("{PREFIXES}{ttl}").into_bytes(),
                RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let p = program(&store.snapshot(), &fixpoint(), &[Id::DEFAULT_GRAPH]).unwrap();
        assert!(p.plan.reason.is_some(), "{ttl}");
    };
    for clause in [
        "FROM <urn:ref> WHERE { $this <urn:p> ?v }",
        "WHERE { GRAPH ?g { $this <urn:p> ?v } }",
        "WHERE { FILTER EXISTS { GRAPH <urn:ref> { $this <urn:p> ?x } } BIND(1 AS ?v) }",
        "WHERE { BIND(NOW() AS ?v) }",
        "WHERE { BIND(RAND() AS ?v) }",
        "WHERE { BIND(UUID() AS ?v) }",
        // the service cache changes without a change to the input graphs
        "WHERE { ?v <http://jena.apache.org/service-enhancer#cacheLs> () }",
        "WHERE { BIND(1 AS ?v) FILTER NOT EXISTS {
            ?id <http://jena.apache.org/service-enhancer#cacheLs> ?service } }",
    ] {
        blocked(&format!("ex:S a sh:NodeShape ; sh:targetNode ex:a ;
            sh:rule [ a sh:SPARQLRule ; sh:construct '''CONSTRUCT {{ $this <urn:seen> ?v }} {clause}''' ] ."));
    }
    blocked("ex:S a sh:NodeShape ; sh:targetNode ex:a ;
        sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:p ; sh:object ex:b ;
            sh:condition [ sh:sparql [ sh:select '''SELECT $this WHERE { GRAPH <urn:ref> { $this <urn:p> ?x } }''' ] ] ] .");
    blocked("ex:S a sh:NodeShape ; sh:targetNode ex:a ;
        sh:rule [ a sh:TripleRule ; sh:subject sh:this ; sh:predicate ex:p ; sh:object [ sh:sparqlExpr 'RAND()' ] ] .");
    blocked(
        "ex:Person <http://spinrdf.org/spin#rule> ex:rule .
        ex:rule a <http://spinrdf.org/sp#Construct> ; <http://spinrdf.org/sp#text> '''
            CONSTRUCT { ?this <urn:seen> ?v } WHERE { GRAPH <urn:ref> { ?this <urn:p> ?v } }''' .",
    );
}
