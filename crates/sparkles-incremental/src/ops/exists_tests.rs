use super::*;
use crate::budget::ViewBudget;
use crate::circuit::{Advance, Circuit, DeltaSet};
use crate::compile::{Kind, compile};
use crate::ops::{Node, Op};
use crate::pass::{Pass, Vis};
use crate::prov::Provenance;
use crate::terms::Terms;
use oxrdf::Term;
use sparkles_core::error::Error;
use sparkles_core::io::{RdfFormat, Source};
use sparkles_core::sparql::pool::QueryPool;
use sparkles_core::sparql::{self, QueryOptions};
use sparkles_core::store::{Store, StoreOptions};
use sparkles_core::task::Control;

const PREFIX: &str = "PREFIX : <http://ex/> ";

fn find_exists(n: &Node) -> Option<&ExistsOp> {
    if let Op::Exists(e) = &n.op {
        return Some(e);
    }
    for c in n.children() {
        if let Some(e) = find_exists(c) {
            return Some(e);
        }
    }
    None
}

fn find_exists_mut(n: &mut Node) -> Option<&mut ExistsOp> {
    match &mut n.op {
        Op::Exists(e) => Some(e),
        Op::Filter(o) => find_exists_mut(&mut o.inner),
        Op::Extend(o) => find_exists_mut(&mut o.inner),
        Op::Project(o) => find_exists_mut(&mut o.inner),
        Op::Distinct(o) => find_exists_mut(&mut o.inner),
        Op::Group(o) => find_exists_mut(&mut o.inner),
        Op::Template(o) => find_exists_mut(&mut o.inner),
        Op::Window(o) => find_exists_mut(&mut o.inner),
        Op::Union(o) => find_exists_mut(&mut o.left).or_else(|| find_exists_mut(&mut o.right)),
        Op::Join(o) => find_exists_mut(&mut o.left).or_else(|| find_exists_mut(&mut o.right)),
        Op::Match(o) => find_exists_mut(&mut o.left).or_else(|| find_exists_mut(&mut o.right)),
        _ => None,
    }
}

fn canon(t: &Option<Term>) -> String {
    match t {
        None => "UNDEF".into(),
        Some(Term::BlankNode(_)) => "_:b".into(),
        Some(t) => t.to_string(),
    }
}

fn oracle(store: &Store, q: &str, cols: &[String], kind: Kind) -> Vec<String> {
    let r = sparql::query(
        store.snapshot(),
        &format!("{PREFIX}{q}"),
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
    )
    .expect("oracle query");
    let mut out: Vec<String> = match kind {
        Kind::Select => {
            let idx: Vec<usize> = cols
                .iter()
                .map(|c| r.variables().iter().position(|v| v == c).expect("column"))
                .collect();
            r.test_application_rows()
                .iter()
                .map(|row| {
                    idx.iter()
                        .map(|&i| canon(&row[i]))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .collect()
        }
        Kind::Ask => {
            if r.boolean {
                vec!["true".into()]
            } else {
                vec![]
            }
        }
        Kind::Construct => r
            .triples()
            .iter()
            .map(|t| {
                format!(
                    "{} {} {}",
                    canon(&Some(Term::from(t.subject.clone()))),
                    t.predicate,
                    canon(&Some(t.object.clone()))
                )
            })
            .collect(),
    };
    out.sort();
    out
}

fn circuit_rows(c: &Circuit) -> Vec<String> {
    let mut out = Vec::new();
    for (row, w) in c.rows() {
        assert!(w > 0, "negative weight in circuit result");
        let s = row.iter().map(canon).collect::<Vec<_>>().join(" ");
        for _ in 0..w {
            out.push(s.clone());
        }
    }
    out.sort();
    out
}

fn upd(store: &Store, text: &str) {
    sparql::update::update(store, &format!("{PREFIX}{text}"), &QueryOptions::default())
        .expect("update");
}

fn build_circuit(store: &Store, q: &str) -> Circuit {
    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).expect("parse");
    let mut c = Circuit::new(compile(&parsed, None).expect("compile"), None);
    c.build(store.snapshot(), &Control::none()).expect("build");
    c
}

fn advance(store: &Store, c: &mut Circuit) -> Advance {
    let d = DeltaSet::read(store, c.applied, &Control::none());
    assert!(d.complete, "delta must be complete");
    let adv = c.advance(&d, &Control::none()).expect("advance");
    assert!(!matches!(adv, Advance::Reset(_)), "unexpected reset");
    adv
}

fn assert_matches_oracle(store: &Store, c: &Circuit, q: &str, label: &str) {
    let ex = find_exists(&c.root).expect("circuit must contain ExistsOp");
    ex.assert_invariants();
    let want = oracle(store, q, &c.columns(), c.kind);
    let got = circuit_rows(c);
    assert_eq!(got, want, "{label}: {q}");
}

#[test]
fn table_bytes_for_matches_hashbrown_allocation_size() {
    let mut map: FxHbMap<ProjKey, PostingList> = FxHbMap::default();
    let mut ht: HashTable<u32> = HashTable::new();
    for i in 0u32..512 {
        let k = ProjKey([
            Id::from_i64(i as i64).unwrap(),
            Id::UNDEF,
            Id::UNDEF,
            Id::UNDEF,
        ]);
        map.insert(k, PostingList::One(i));
        assert_eq!(
            table_bytes_for::<(ProjKey, PostingList)>(map.capacity()),
            map.allocation_size(),
            "map allocation mismatch at {i}"
        );
        ht.insert_unique(i as u64, i, |&x| x as u64);
        assert_eq!(
            table_bytes_for::<u32>(ht.capacity()),
            ht.allocation_size(),
            "hashtable allocation mismatch at {i}"
        );
    }
}

/// Differential test across selective single-key changes, multi-column probes, repeated
/// outer variables in a probe, multi-probe candidate deduplication, and `GRAPH ?g`.
#[test]
fn exists_indexed_differential_selective_and_multikey() {
    let queries = [
        // Single-column projection with inner filter referencing outer ?a
        "SELECT ?p ?a WHERE { ?p :age ?a FILTER EXISTS { ?p :knows ?q . ?q :age ?b FILTER(?b > ?a) } }",
        // Two-column projection in a single triple pattern (?p :rel ?t) with correlated filter
        "SELECT ?p ?t ?a WHERE { ?p :memberOf ?t ; :age ?a FILTER EXISTS { ?p :rel ?t . ?p :flag ?f FILTER(?f * 100 > ?a) } }",
        // Repeated outer variable in one triple pattern (?p :self ?p)
        "SELECT ?p ?a WHERE { ?p :age ?a FILTER EXISTS { ?p :self ?p . FILTER(?a > 10) } }",
        // Disjunction of two EXISTS sharing and splitting projections (candidate dedup!)
        "SELECT ?p ?a ?t WHERE { ?p :age ?a ; :memberOf ?t FILTER(EXISTS { ?p :knows ?q FILTER(?a > 10) } || EXISTS { ?p :rel ?t FILTER(?a > 5) }) }",
        // Outer variable in GRAPH position with correlated filter
        "SELECT ?p ?g ?a WHERE { ?p :inGraph ?g ; :age ?a FILTER EXISTS { GRAPH ?g { ?p :flag ?f FILTER(?f * 100 > ?a) } } }",
    ];

    let store = Store::in_memory(StoreOptions::default());
    upd(
        &store,
        "INSERT DATA {
            :p1 :age 10 ; :memberOf :t1 ; :inGraph :g1 .
            :p2 :age 20 ; :memberOf :t1 ; :inGraph :g1 .
            :p3 :age 30 ; :memberOf :t2 ; :inGraph :g2 .
            :p4 :age 40 ; :memberOf :t2 ; :inGraph :g2 .
            :p5 :age 15 ; :memberOf :t3 ; :inGraph :g3 .
            :p1 :knows :p2 .
            :p2 :rel :t1 ; :flag 1 .
            :p3 :self :p3 .
            GRAPH :g1 { :p1 :flag 1 }
            GRAPH :g2 { :p3 :flag 0 }
        }",
    );

    let mut circuits: Vec<Circuit> = queries
        .iter()
        .map(|q| {
            let c = build_circuit(&store, q);
            let ex = find_exists(&c.root).expect("expected ExistsOp");
            assert!(ex.scoped(), "expected scoped ExistsOp for {q}");
            assert_matches_oracle(&store, &c, q, "initial");
            c
        })
        .collect();

    let steps = [
        // Selective single-key right insert affecting only :p2
        "INSERT DATA { :p2 :knows :p3 . :p2 :knows :p4 }",
        // Duplicate bindings on same key + multi-probe simultaneous hit on :p1
        "INSERT DATA { :p1 :rel :t1 . :p1 :flag 5 . :p1 :knows :p3 . :p1 :knows :p4 . :p1 :self :p1 }",
        // Non-matching right key (must inspect 0 rows on single-key queries)
        "INSERT DATA { :p999 :rel :t999 . :p999 :flag 9 . :p999 :self :p999 . GRAPH :g999 { :p999 :flag 1 } }",
        // Non-matching self-pattern quad (:p4 != :p5)
        "INSERT DATA { :p4 :self :p5 }",
        // Matching self-pattern quad
        "INSERT DATA { :p4 :self :p4 }",
        // Graph update in :g2 affecting only :g2 rows
        "INSERT DATA { GRAPH :g2 { :p3 :flag 2 . :p4 :flag 3 } }",
        // Delete right triples selectively
        "DELETE DATA { :p1 :knows :p2 . :p1 :knows :p3 . :p1 :knows :p4 . :p2 :flag 1 . GRAPH :g1 { :p1 :flag 1 } }",
        // Simultaneous left + right delta (delete :p3, update :p5, insert :p6)
        "DELETE DATA { :p3 :age 30 ; :memberOf :t2 ; :self :p3 } ;
         INSERT DATA { :p6 :age 12 ; :memberOf :t1 ; :inGraph :g1 ; :rel :t1 ; :flag 1 . :p5 :knows :p4 }",
    ];

    for (idx, step_upd) in steps.iter().enumerate() {
        upd(&store, step_upd);
        for (c, q) in circuits.iter_mut().zip(&queries) {
            advance(&store, c);
            assert_matches_oracle(&store, c, q, &format!("step {idx}"));
        }
        // Check selective inspection on step 2 (non-matching right key :p999) for query 1 & 2.
        if idx == 2 {
            assert_eq!(find_exists(&circuits[1].root).unwrap().last_inspected(), 0);
            assert_eq!(find_exists(&circuits[2].root).unwrap().last_inspected(), 0);
            assert_eq!(find_exists(&circuits[4].root).unwrap().last_inspected(), 0);
        }
    }
}

/// Differential test for partially unbound left rows (`OPTIONAL` producing all 4 boundness
/// masks `(B,B)`, `(B,U)`, `(U,B)`, `(U,U)` on a 2-column probe, plus transitions as unbound
/// rows appear, disappear, and reappear).
#[test]
fn exists_indexed_differential_partially_unbound() {
    let queries = [
        "SELECT ?s ?a ?b WHERE {
            ?s :item true
            OPTIONAL { ?s :a ?a }
            OPTIONAL { ?s :b ?b }
            FILTER EXISTS { ?a :link ?b . ?a :ok ?v FILTER(?v > 0) }
        }",
        "SELECT ?s ?a ?b WHERE {
            ?s :item true
            OPTIONAL { ?s :a ?a }
            OPTIONAL { ?s :b ?b }
            FILTER NOT EXISTS { ?a :link ?b . FILTER(BOUND(?a) || BOUND(?b)) }
        }",
    ];

    let store = Store::in_memory(StoreOptions::default());
    upd(
        &store,
        "INSERT DATA {
            :s1 :item true ; :a :a1 ; :b :b1 .
            :s2 :item true ; :a :a1 .
            :s3 :item true ; :b :b2 .
            :s4 :item true .
            :s5 :item true ; :a :a2 ; :b :b2 .
            :a1 :ok 1 .
            :a2 :ok 1 .
        }",
    );

    let mut circuits: Vec<Circuit> = queries
        .iter()
        .map(|q| {
            let c = build_circuit(&store, q);
            assert!(find_exists(&c.root).expect("ExistsOp").scoped());
            assert_matches_oracle(&store, &c, q, "initial");
            c
        })
        .collect();

    let steps = [
        // Matches (a1, b2): must hit (B,U) row :s2 (a1, UNDEF), (U,B) row :s3 (UNDEF, b2),
        // and (U,U) row :s4 (UNDEF, UNDEF), but NOT (a1, b1) or (a2, b2).
        "INSERT DATA { :a1 :link :b2 }",
        // Add (a1, b1): now hits :s1 (a1, b1) as well.
        "INSERT DATA { :a1 :link :b1 }",
        // Retract (a1, b2): :s3 (UNDEF, b2) flips back!
        "DELETE DATA { :a1 :link :b2 }",
        // Remove all unbound rows (:s2, :s3, :s4) so present_masks collapses to only 0b11!
        "DELETE DATA { :s2 :item true . :s3 :item true . :s4 :item true }",
        // Now right delta on (a2, b2) uses single-mask fast path; hits :s5.
        "INSERT DATA { :a2 :link :b2 }",
        // Re-introduce unbound rows (:s2, :s4) after masks collapsed!
        "INSERT DATA { :s2 :item true . :s4 :item true }",
        // Delete all links so all rows flip back.
        "DELETE DATA { :a1 :link :b1 . :a2 :link :b2 }",
        // Multiple right links in one commit touching overlapping unbound masks (dedup check).
        "INSERT DATA { :a1 :link :b1 . :a1 :link :b2 . :a2 :link :b1 . :a2 :link :b2 }",
    ];

    for (idx, step_upd) in steps.iter().enumerate() {
        upd(&store, step_upd);
        for (c, q) in circuits.iter_mut().zip(&queries) {
            advance(&store, c);
            assert_matches_oracle(&store, c, q, &format!("step {idx}"));
        }
    }
    // Also test a 4-column probe (GRAPH ?g { ?s ?p ?o }) with mixed bound/unbound masks
    // across all 4 positions (arity == 4, mask bits 0..15).
    let q4 = "SELECT ?id ?g ?s ?p ?o WHERE {
        ?id :row true
        OPTIONAL { ?id :g ?g }
        OPTIONAL { ?id :s ?s }
        OPTIONAL { ?id :p ?p }
        OPTIONAL { ?id :o ?o }
        FILTER EXISTS { GRAPH ?g { ?s ?p ?o } FILTER(BOUND(?id)) }
    }";
    let store4 = Store::in_memory(StoreOptions::default());
    upd(
        &store4,
        "INSERT DATA {
            :r1 :row true ; :g :g1 ; :s :x1 ; :p :pred ; :o :y1 .
            :r2 :row true ; :g :g1 ; :s :x1 ; :p :pred .
            :r3 :row true ; :s :x1 ; :o :y1 .
            :r4 :row true ; :g :g2 ; :p :pred ; :o :y2 .
            :r5 :row true .
        }",
    );
    let mut c4 = build_circuit(&store4, q4);
    assert!(find_exists(&c4.root).expect("ExistsOp for 4-col").scoped());
    assert_matches_oracle(&store4, &c4, q4, "4-col init");
    for (idx, u) in [
        "INSERT DATA { GRAPH :g1 { :x1 :pred :y2 } }",
        "INSERT DATA { GRAPH :g1 { :x1 :pred :y1 } }",
        "INSERT DATA { GRAPH :g2 { :x9 :pred :y2 } }",
        "DELETE DATA { GRAPH :g1 { :x1 :pred :y1 } }",
        "DELETE DATA { :r5 :row true }",
        "DELETE DATA { GRAPH :g1 { :x1 :pred :y2 } . GRAPH :g2 { :x9 :pred :y2 } }",
    ]
    .iter()
    .enumerate()
    {
        upd(&store4, u);
        advance(&store4, &mut c4);
        assert_matches_oracle(&store4, &c4, q4, &format!("4-col step {idx}"));
    }
}

/// Verifies both permanently unscoped `ExistsOp` (property path) and scoped `ExistsOp`
/// with a 0-column constant probe that falls back to the all-rows route only when that
/// constant probe matches.
#[test]
fn exists_indexed_differential_unscoped_route() {
    let store = Store::in_memory(StoreOptions::default());
    upd(
        &store,
        "INSERT DATA {
            :p1 :v 1 . :p2 :v 2 . :p3 :v 3 . :p4 :v 4 . :p5 :v 5 .
            :p1 :knows :mid .
            :p2 :tag 10 .
        }",
    );

    // 1. Permanently unscoped (correlated property path EXISTS)
    let q_unscoped =
        "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :knows+ :goal FILTER(?v > 0) } }";
    let mut c_unscoped = build_circuit(&store, q_unscoped);
    {
        let ex = find_exists(&c_unscoped.root).expect("ExistsOp");
        assert!(!ex.scoped(), "property path EXISTS must be unscoped");
        assert!(
            ex.projections.is_empty(),
            "unscoped ExistsOp needs no projection index"
        );
    }
    assert_matches_oracle(&store, &c_unscoped, q_unscoped, "unscoped init");

    // 2. Scoped with one 1-col probe (?p :tag ?t) and one 0-col probe (:cfg :on true)
    let q_mixed = "SELECT ?p ?v WHERE { ?p :v ?v FILTER(EXISTS { ?p :tag ?t FILTER(?t > ?v) } || EXISTS { :cfg :on true }) }";
    let mut c_mixed = build_circuit(&store, q_mixed);
    assert!(find_exists(&c_mixed.root).expect("ExistsOp").scoped());
    assert_matches_oracle(&store, &c_mixed, q_mixed, "mixed init");

    // Change matching only the scoped probe (?p :tag ?t) on :p3 -> indexed lookup!
    upd(&store, "INSERT DATA { :p3 :tag 20 }");
    advance(&store, &mut c_mixed);
    assert_matches_oracle(&store, &c_mixed, q_mixed, "mixed scoped hit");
    assert_eq!(
        find_exists(&c_mixed.root).unwrap().last_inspected(),
        1,
        "scoped probe hit must inspect only the 1 matching row"
    );

    // Change matching the 0-col probe (:cfg :on true) -> all-rows route!
    upd(&store, "INSERT DATA { :cfg :on true }");
    advance(&store, &mut c_mixed);
    assert_matches_oracle(&store, &c_mixed, q_mixed, "mixed unscoped hit");
    assert_eq!(
        find_exists(&c_mixed.root).unwrap().last_inspected(),
        5,
        "0-col probe match must visit all 5 live rows"
    );

    // Retract :cfg :on true -> all-rows route restores exact per-row answers.
    upd(&store, "DELETE DATA { :cfg :on true }");
    advance(&store, &mut c_mixed);
    assert_matches_oracle(&store, &c_mixed, q_mixed, "mixed unscoped retract");
    assert_eq!(find_exists(&c_mixed.root).unwrap().last_inspected(), 5);

    // Unscoped property-path update: connects :mid -> :goal, activating :p1.
    upd(&store, "INSERT DATA { :mid :knows :goal }");
    advance(&store, &mut c_unscoped);
    assert_matches_oracle(&store, &c_unscoped, q_unscoped, "unscoped path add");
    assert_eq!(find_exists(&c_unscoped.root).unwrap().last_inspected(), 5);

    upd(&store, "DELETE DATA { :mid :knows :goal }");
    advance(&store, &mut c_unscoped);
    assert_matches_oracle(&store, &c_unscoped, q_unscoped, "unscoped path remove");
}

/// Exercises PostingList One <-> Many transitions, swap-remove of first/middle/last entries
/// in both shared and distinct posting lists, full drain to empty, reinsertion, checkpoint
/// `save`/`load`, and annotated `init_a`/`delta_a` maintenance.
#[test]
fn exists_indexed_deletions_reinsertions_persistence_and_prov() {
    let q = "SELECT ?p ?v WHERE {
        ?p :k ?k ; :v ?v
        FILTER EXISTS { ?p :gate ?g FILTER(?g > ?v) }
    }";
    let store = Store::in_memory(StoreOptions::default());
    // Multiple rows share the same ?p key (:p1 has 4 rows -> PostingList::Many, :p2 has 2, :p3 has 1).
    upd(
        &store,
        "INSERT DATA {
            :p1 :k 1 ; :v 1, 2, 3, 4 .
            :p2 :k 1 ; :v 10, 20 .
            :p3 :k 1 ; :v 5 .
            :p1 :gate 3 .
            :p2 :gate 15 .
        }",
    );

    let mut c = build_circuit(&store, q);
    assert_matches_oracle(&store, &c, q, "init");

    // Provenance circuit exercising init_a / delta_a on the exact same sequence.
    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();
    let mut c_prov = Circuit::new(compile(&parsed, None).unwrap(), None);
    c_prov.set_provenance(Provenance::Lineage).unwrap();
    c_prov.build(store.snapshot(), &Control::none()).unwrap();
    assert_matches_oracle(&store, &c_prov, q, "prov init");

    let steps = [
        // Delete rows from :p1 (Many len 4 -> 2 -> 1 -> One) and :p3 (One -> removed)
        "DELETE DATA { :p1 :v 1, 2 . :p3 :v 5 }",
        // Delete another from :p1 so Many(2) transitions back to One(1)
        "DELETE DATA { :p1 :v 3 }",
        // Trigger right delta on :p1 while in One state
        "INSERT DATA { :p1 :gate 10 }",
        // Reinsert rows into :p1 (One -> Many) and :p3 (absent -> One), plus weight > 1 via second :k
        "INSERT DATA { :p1 :k 2 ; :v 1, 2, 3 . :p3 :v 5 ; :gate 9 }",
        // Reduce multiplicity (weight 2 -> 1) without deleting row
        "DELETE DATA { :p1 :k 2 }",
        // Drain EVERYTHING to empty
        "DELETE DATA { :p1 :k 1 . :p2 :k 1 . :p3 :k 1 }",
        // Reinsert from completely empty state
        "INSERT DATA { :p1 :k 1 ; :v 1, 2 ; :gate 2 . :p4 :k 1 ; :v 8 ; :gate 9 }",
    ];

    for (idx, step_upd) in steps.iter().enumerate() {
        upd(&store, step_upd);
        advance(&store, &mut c);
        advance(&store, &mut c_prov);
        assert_matches_oracle(&store, &c, q, &format!("step {idx}"));
        assert_matches_oracle(&store, &c_prov, q, &format!("prov step {idx}"));

        // After draining to empty (step 5), live state bytes must return to 0.
        if idx == 5 {
            assert_eq!(find_exists(&c.root).unwrap().bytes(), 0);
            assert_eq!(find_exists(&c_prov.root).unwrap().bytes(), 0);
        }

        // Round-trip save/load mid-sequence and keep advancing from the decoded circuit.
        if idx == 3 {
            let snap = store.snapshot();
            let encoded = c.encode(&snap).expect("encode");
            let mut restored = Circuit::new(compile(&parsed, None).unwrap(), None);
            restored.decode(&encoded, &snap).expect("decode");
            restored.set_applied(c.applied).expect("set_applied");
            assert_matches_oracle(&store, &restored, q, "restored");
            c = restored;
        }
    }
}

/// Verifies atomic rollback on tight memory-budget refusals (mid-`apply` insertion growth,
/// mid-`affected` union scratch refusal, and checkpoint `load` refusal) as well as logical
/// commit rollback (insert then exact inverse delete).
#[test]
fn exists_indexed_rollback_and_budget_refusals() {
    let q = "SELECT ?p ?a ?b WHERE {
        ?p :row true
        OPTIONAL { ?p :a ?a }
        OPTIONAL { ?p :b ?b }
        FILTER(EXISTS { ?a :r1 ?x FILTER(?x > 0) } || EXISTS { ?b :r2 ?y FILTER(?y > 0) })
    }";
    let store = Store::in_memory(StoreOptions::default());
    let mut init_data = String::from("INSERT DATA { ");
    for i in 0..40 {
        init_data.push_str(&format!(":p{i} :row true ; :a :a{i} ; :b :b{i} . "));
    }
    init_data.push_str(":u1 :row true ; :a :a0 . :u2 :row true ; :b :b0 . :u3 :row true . ");
    init_data.push_str(":a0 :r1 1 . :b1 :r2 1 . }");
    upd(&store, &init_data);

    let pool = QueryPool::new(16 << 20);
    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();
    let mut c = Circuit::new(compile(&parsed, None).unwrap(), None);
    c.set_pool(Some(pool.clone()), Some(pool.work_parent()));
    c.build(store.snapshot(), &Control::none()).unwrap();
    assert_matches_oracle(&store, &c, q, "init");

    // 1. Mid-`apply` budget refusal rollback: delete 10 existing rows and insert 400 new rows
    //    under a tight local limit that cannot hold the new projection index entries.
    let before_snap = store.snapshot();
    let before_entries: Vec<(Row, i64, bool)> = {
        let ex = find_exists(&c.root).unwrap();
        let mut v: Vec<_> = ex
            .entries
            .iter()
            .map(|e| (e.row.clone(), e.weight, e.held))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    };
    let before_bytes = find_exists(&c.root).unwrap().bytes();
    assert!(before_bytes > 0);

    let mut delta_upd = String::from("DELETE DATA { ");
    for i in 0..10 {
        delta_upd.push_str(&format!(":p{i} :row true . "));
    }
    delta_upd.push_str("} ; INSERT DATA { ");
    for i in 100..500 {
        delta_upd.push_str(&format!(":p{i} :row true ; :a :a{i} ; :b :b{i} . "));
    }
    delta_upd.push('}');
    upd(&store, &delta_upd);

    let d_fail = DeltaSet::read(&store, c.applied, &Control::none());
    let tight_limit = c.bytes().saturating_add(4 * 1024);
    c.max_memory_bytes = Some(tight_limit);
    let err = c
        .advance(&d_fail, &Control::none())
        .err()
        .expect("expected BudgetExceeded on tight limit during ExistsOp::apply");
    assert!(
        matches!(err, Error::BudgetExceeded(_)),
        "expected BudgetExceeded, got {err:?}"
    );

    // ExistsOp must have rolled back every deletion and partial insertion cleanly!
    {
        let ex = find_exists(&c.root).unwrap();
        ex.assert_invariants();
        let mut after_entries: Vec<_> = ex
            .entries
            .iter()
            .map(|e| (e.row.clone(), e.weight, e.held))
            .collect();
        after_entries.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            after_entries, before_entries,
            "ExistsOp state must roll back identically on mid-apply budget refusal"
        );
    }

    // ExistsOp rolled back locally, but the circuit cannot assume that
    // every other operator did. Retry the same complete delta from the
    // last publication, then resume incremental maintenance below.
    c.max_memory_bytes = None;
    assert!(d_fail.complete && c.rebuild_pending);
    assert!(matches!(
        c.advance(&d_fail, &Control::none()).unwrap(),
        Advance::Reset(_)
    ));
    assert!(!c.rebuild_pending);
    assert_matches_oracle(&store, &c, q, "after retry following rollback");

    // 2. Direct mid-`affected` temporary union buffer budget refusal:
    //    Use a tight ViewBudget directly on a Pass so `affected` refuses while growing
    //    `matched_postings` / `seen_rows` on a multi-key right delta touching all 430 rows.
    let mut right_burst = String::from("INSERT DATA { ");
    for i in 100..500 {
        right_burst.push_str(&format!(":a{i} :r1 1 . :b{i} :r2 1 . "));
    }
    right_burst.push('}');
    upd(&store, &right_burst);
    let d_burst = DeltaSet::read(&store, c.applied, &Control::none());
    {
        let ex = find_exists_mut(&mut c.root).unwrap();
        let vis = Vis::new(None, &d_burst.snapshot);
        let mut terms = Terms::default();
        let ctl = Control::none();
        let tiny_budget = ViewBudget::new(Some(256), Some(pool.work_parent()));
        let mut pass = Pass::new(
            d_burst.snapshot.clone(),
            Some(d_burst.old().unwrap()),
            &d_burst.added,
            &d_burst.removed,
            &mut terms,
            &vis,
            None,
            &ctl,
            &c.vars,
        );
        pass.budget = Some(tiny_budget.handle());
        let err = ex
            .affected(&mut pass)
            .expect_err("expected BudgetExceeded on temporary union buffer");
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded, got {err:?}"
        );
        ex.assert_invariants();
        drop(pass);
        drop(tiny_budget.drain_retired());
    }
    // Advancing with normal budget still matches oracle identically.
    advance(&store, &mut c);
    assert_matches_oracle(&store, &c, q, "after affected refusal retry");

    // 3. Logical commit rollback (apply inverse delta undoing `right_burst`).
    let undo_burst = right_burst.replacen("INSERT DATA", "DELETE DATA", 1);
    upd(&store, &undo_burst);
    advance(&store, &mut c);
    assert_matches_oracle(&store, &c, q, "logical commit rollback");

    // 4. Checkpoint `load` tight budget refusal must fail cleanly and leak 0 pool credit.
    let snap = store.snapshot();
    let encoded = c.encode(&snap).unwrap();
    let pool_before = pool.granted();
    {
        let mut tight_restore = Circuit::new(compile(&parsed, None).unwrap(), None);
        tight_restore.set_pool(Some(pool.clone()), Some(pool.work_parent()));
        // Budget covers checkpoint buffer but NOT the full indexed ExistsOp state.
        tight_restore.max_memory_bytes = Some(encoded.len() as u64 + 1024);
        let err = tight_restore
            .decode(&encoded, &snap)
            .expect_err("expected BudgetExceeded during checkpoint load");
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded on load, got {err:?}"
        );
    }
    assert_eq!(
        pool.granted(),
        pool_before,
        "failed checkpoint load must leak 0 pool credit"
    );

    drop(before_snap);
    drop(c);
    assert_eq!(
        pool.granted(),
        0,
        "dropping circuit must return all pool credit to exact 0"
    );
}

/// Scale test: 60,000 left rows with a 1-row right delta must inspect O(1) rows (orders of
/// magnitude fewer than linear scan) and handle large duplicate-key right bursts without
/// quadratic deduplication.
#[test]
fn exists_indexed_scale_60k_left_1_right_delta() {
    const N: usize = 60_000;
    let q = "SELECT ?s ?v WHERE { ?s :left ?v FILTER EXISTS { ?s :right ?w FILTER(?w > ?v) } }";

    let store = Store::in_memory(StoreOptions::default());
    let mut nt = String::with_capacity(N * 48);
    for i in 0..N {
        nt.push_str(&format!(
            "<http://ex/s{i}> <http://ex/left> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
        ));
    }
    store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .expect("bulk load 60k rows");

    let mut c = build_circuit(&store, q);
    {
        let ex = find_exists(&c.root).expect("ExistsOp");
        assert!(ex.scoped(), "scale query must be scoped");
        assert_eq!(ex.live_rows(), N);
        assert!(ex.bytes() > 0);
        ex.assert_invariants();
    }
    assert_eq!(c.result.total(), 0);

    // 1. Single-row right insert matching exactly 1 of the 60,000 left rows.
    upd(&store, "INSERT DATA { :s42424 :right 99999 }");
    let adv = advance(&store, &mut c);
    let Advance::Changed(changes) = adv else {
        panic!("expected Advance::Changed");
    };
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].1, 1);
    assert_eq!(c.result.total(), 1);
    assert_eq!(
        find_exists(&c.root).unwrap().last_inspected(),
        1,
        "1-row right delta on 60k left rows must inspect exactly 1 row (60,000x fewer than linear)"
    );

    // 2. Single-row right insert on a key not present on the left -> 0 inspections!
    upd(&store, "INSERT DATA { :s_absent :right 123456 }");
    advance(&store, &mut c);
    assert_eq!(c.result.total(), 1);
    assert_eq!(
        find_exists(&c.root).unwrap().last_inspected(),
        0,
        "non-matching right delta must inspect 0 left rows"
    );

    // 3. Single-row right delete retracting :s42424 -> exactly 1 inspection!
    upd(&store, "DELETE DATA { :s42424 :right 99999 }");
    let adv = advance(&store, &mut c);
    let Advance::Changed(changes) = adv else {
        panic!("expected Advance::Changed");
    };
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0].1, -1);
    assert_eq!(c.result.total(), 0);
    assert_eq!(find_exists(&c.root).unwrap().last_inspected(), 1);

    // 4. Duplicate-key burst: 2,000 right quads all touching the same left key :s100
    //    must deduplicate in O(1) per quad and inspect only 1 left row.
    let mut burst = String::from("INSERT DATA { ");
    for w in 0..2000 {
        burst.push_str(&format!(":s100 :right {w} . "));
    }
    burst.push('}');
    upd(&store, &burst);
    advance(&store, &mut c);
    assert_eq!(c.result.total(), 1);
    assert_eq!(
        find_exists(&c.root).unwrap().last_inspected(),
        1,
        "2,000-quad duplicate-key burst must deduplicate to 1 row inspection"
    );
    find_exists(&c.root).unwrap().assert_invariants();
}

/// Regression test (P1): a shared `PostingList::Many` grows during Phase 2 while a
/// deletion is also in the same pass, and a subsequent insertion fails under a tight budget.
/// Admitted peak bytes must cover the growth AND restored `ex.bytes()` must never exceed
/// admitted budget (`tracked >= actual_bytes`) with all row/index invariants intact.
#[test]
fn exists_indexed_rollback_never_exceeds_admitted_budget_on_shared_posting_growth() {
    let q = "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :gate ?g FILTER(?g > ?v) } }";
    let store = Store::in_memory(StoreOptions::default());
    // :p0 has 4 rows -> PostingList::Many with cap 4 (16 bytes).
    // :p1 has 2 rows -> PostingList::Many with cap 4 (deleting 1 row downgrades Many -> One
    // and frees 32 bytes into `freed_for_undo` while keeping `postings` at 224/224).
    upd(
        &store,
        "INSERT DATA {
            :p0 :v 1, 2, 3, 4 .
            :p1 :v 10, 11 .
            :p0 :gate 100 .
        }",
    );

    let mut c = build_circuit(&store, q);
    let snap = store.snapshot();
    let ex = find_exists_mut(&mut c.root).expect("ExistsOp");
    ex.assert_invariants();
    let p_col = if c.vars[ex.inner.schema[0] as usize] == "p" {
        0
    } else {
        1
    };
    let v_col = 1 - p_col;
    let p0_id = snap
        .lookup_term(&Term::NamedNode(
            oxrdf::NamedNode::new("http://ex/p0").unwrap(),
        ))
        .unwrap();
    let p1_row = ex
        .entries
        .iter()
        .find(|e| e.row[p_col] != p0_id)
        .expect("p1 row")
        .row
        .clone();

    // Fill `postings` to exactly 224/224 distinct keys (:p0, :p1, plus 222 other keys)
    // so inserting 1 new distinct key requires a ~29 KiB 448-cap resize while Phase 1
    // evaluates only 2 rows (~3 KiB).
    for i in 0..222i64 {
        let mut r = vec![Id::UNDEF; 2];
        r[p_col] = Id::from_i64(50_000 + i).unwrap();
        r[v_col] = Id::from_i64(i).unwrap();
        ex.insert_row(r.into_boxed_slice(), 1, false);
    }
    ex.assert_invariants();
    assert_eq!(ex.projections[0].postings.len(), 224);
    assert_eq!(ex.projections[0].postings.capacity(), 224);

    // Confirm :p0 starts at cap 4.
    let p0_key = ex.projections[0].key_and_mask(&{
        let mut r = [Id::UNDEF; 2];
        r[p_col] = p0_id;
        r
    });
    match ex.projections[0].postings.get(&p0_key.0) {
        Some(PostingList::Many(v)) => {
            assert_eq!(v.len(), 4);
            assert_eq!(v.capacity(), 4);
        }
        other => panic!("expected Many(len=4, cap=4), got {other:?}"),
    }

    let before_entries: Vec<(Row, i64, bool)> = {
        let mut v: Vec<_> = ex
            .entries
            .iter()
            .map(|e| (e.row.clone(), e.weight, e.held))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    };
    let before_bytes = ex.bytes();

    // Build `dl` with 3 changes:
    // 1. Delete 1 of :p1's 2 rows in Phase 2a (downgrades :p1 from Many(cap=4) -> One,
    //    freeing 32 B into `freed_for_undo` while keeping `postings` at 224/224).
    // 2. Insert 5th row into existing key :p0 (grows Many cap 4 -> 8, +16 settled / +32 peak,
    //    no postings table resize).
    // 3. Insert 225th distinct key (triggers ~29 KiB 448-cap postings resize -> BudgetExceeded!).
    let mut dl: Changes = Vec::new();
    dl.push((p1_row, -1));
    let mut r_grow = vec![Id::UNDEF; 2];
    r_grow[p_col] = p0_id;
    r_grow[v_col] = Id::from_i64(5).unwrap();
    dl.push((r_grow.clone().into_boxed_slice(), 1));
    let mut r_overflow = vec![Id::UNDEF; 2];
    r_overflow[p_col] = Id::from_i64(99_999).unwrap();
    r_overflow[v_col] = Id::from_i64(1).unwrap();
    dl.push((r_overflow.into_boxed_slice(), 1));

    // Tight budget: easily fits Phase 1 (2-row eval ~3 KiB) + :p0's posting growth (+48 B)
    // + `freed_for_undo` (+32 B), but strictly refuses the ~29 KiB 448-cap postings resize.
    let grow_peak = ex.bytes_for_insert(&r_grow);
    let tight_limit = grow_peak + 12 * 1024;
    let resize_bytes = table_bytes_for::<(ProjKey, PostingList)>(448) as u64;
    assert!(tight_limit < grow_peak + resize_bytes);
    let pool = QueryPool::new(16 << 20);
    let budget = ViewBudget::new(Some(tight_limit), Some(pool.work_parent()));
    budget.try_set_state(before_bytes).unwrap();
    {
        let vis = Vis::new(None, &snap);
        let mut terms = Terms::default();
        let ctl = Control::none();
        let mut pass = Pass::new(
            snap.clone(),
            Some(snap.clone()),
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &ctl,
            &c.vars,
        );
        pass.budget = Some(budget.handle());
        pass.pool = Some(pool.clone());
        let dl_g = Guarded::new(dl, pass.scratch_lease());
        let aff_g = Guarded::new(Vec::new(), pass.scratch_lease());
        let err = ex
            .apply_core(&mut pass, dl_g, aff_g, None)
            .err()
            .expect("expected BudgetExceeded after shared posting growth");
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded, got {err:?}"
        );
        drop(pass);
    }

    // Verify :p0's posting actually grew to cap 8 and then rolled back to 4 live entries.
    match ex.projections[0].postings.get(&p0_key.0) {
        Some(PostingList::Many(v)) => {
            assert_eq!(v.len(), 4);
            assert!(
                v.capacity() >= 8,
                "shared posting must have grown before the later insert failed"
            );
        }
        other => panic!("expected grown Many(len=4, cap>=8), got {other:?}"),
    }

    // Critical P1 invariant: admitted live credit (`state_bytes + pass_bytes`) must cover
    // the full restored `ex.bytes()` without clamping on `abort_pass`, and peak must stay
    // within `tight_limit`.
    let admitted = budget.live_credit();
    let restored_bytes = ex.bytes();
    assert!(
        restored_bytes > before_bytes,
        "grown posting vector must be reflected in restored_bytes ({restored_bytes} > {before_bytes})"
    );
    assert!(
        admitted >= restored_bytes,
        "admitted budget ({admitted}) must cover restored state ({restored_bytes})"
    );
    assert!(
        admitted <= tight_limit,
        "admitted bytes ({admitted}) must stay within tight_limit ({tight_limit})"
    );
    budget.abort_pass(restored_bytes);
    assert_eq!(
        budget.live_credit(),
        restored_bytes,
        "abort_pass must settle exact restored_bytes without clamping"
    );
    drop(budget.drain_retired());
    drop(budget);
    assert_eq!(pool.granted(), 0, "pool credit must return to exact 0");

    ex.assert_invariants();
    let mut after_entries: Vec<_> = ex
        .entries
        .iter()
        .map(|e| (e.row.clone(), e.weight, e.held))
        .collect();
    after_entries.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        after_entries, before_entries,
        "rollback must restore exact pre-pass rows, weights, and held flags"
    );
}

/// Regression test (P2): cancellation is polled directly during analysis, insertions,
/// surviving updates, and deletions, firing mid-mutation (after at least one insertion
/// and deletion/update) and rolling back cleanly within admitted budget.
#[test]
fn exists_indexed_phase2_rollback_after_deletes_and_partial_inserts() {
    use crate::pass::BuildChecks;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let q = "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :gate ?g FILTER(?g > ?v) } }";
    let store = Store::in_memory(StoreOptions::default());
    // Load 1,300 rows so we can test both mid-Phase-2a (insertions) and mid-Phase-2c (deletions).
    let mut nt = String::with_capacity(1300 * 64);
    for i in 0..1300 {
        nt.push_str(&format!(
            "<http://ex/p{i}> <http://ex/v> \"{i}\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n"
        ));
    }
    nt.push_str(
        "<http://ex/p0> <http://ex/gate> \"9999\"^^<http://www.w3.org/2001/XMLSchema#integer> .\n",
    );
    store
        .load(&[Source::from_bytes(
            nt.into_bytes(),
            RdfFormat::NTriples,
            None,
        )])
        .unwrap();

    let mut c = build_circuit(&store, q);
    let snap = store.snapshot();
    let ex = find_exists_mut(&mut c.root).expect("ExistsOp");
    ex.assert_invariants();
    let p_col = if c.vars[ex.inner.schema[0] as usize] == "p" {
        0
    } else {
        1
    };
    let v_col = 1 - p_col;

    let before_entries: Vec<(Row, i64, bool)> = {
        let mut v: Vec<_> = ex
            .entries
            .iter()
            .map(|e| (e.row.clone(), e.weight, e.held))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    };

    // Boundary A: cancel mid-Phase-2b (insertions) AFTER all 5 physical deletions AND 284
    // insertions have already mutated `ex`.
    // Phase 1 ticks = 4*1200 + 3*5 + 3*5 = 4830 (4 control checks: 1024, 2048, 3072, 4096).
    // Phase 2a = 5 physical deletion ticks (4835).
    // 5th control check fires at tick 5120 -> Phase 2b insert idx = 5120 - 4836 = 284!
    {
        let mut dl: Changes = Vec::new();
        for entry in ex.entries.iter().take(5) {
            dl.push((entry.row.clone(), -entry.weight)); // 5 deletes
        }
        for entry in ex.entries.iter().skip(5).take(5) {
            dl.push((entry.row.clone(), 1)); // 5 surviving weight updates
        }
        for i in 0..1200i64 {
            let mut r = vec![Id::UNDEF; 2];
            r[p_col] = Id::from_i64(100_000 + i).unwrap();
            r[v_col] = Id::from_i64(i).unwrap();
            dl.push((r.into_boxed_slice(), 1));
        }

        let pool = QueryPool::new(16 << 20);
        let before_bytes = ex.bytes();
        let budget = ViewBudget::new(None, Some(pool.work_parent()));
        budget.try_set_state(before_bytes).unwrap();
        let calls = AtomicUsize::new(0);
        let check_fn = || -> Result<()> {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n >= 5 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let vis = Vis::new(None, &snap);
        let mut terms = Terms::default();
        let ctl = Control::none();
        let mut pass = Pass::new(
            snap.clone(),
            Some(snap.clone()),
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &ctl,
            &c.vars,
        );
        let cancellation = sparkles_core::task::Cancellation::from_flags([]);
        pass.budget = Some(budget.handle());
        pass.pool = Some(pool.clone());
        pass.build_checks = Some(BuildChecks {
            check: &check_fn,
            cancellation: &cancellation,
        });
        let dl_g = Guarded::new(dl, pass.scratch_lease());
        let aff_g = Guarded::new(Vec::new(), pass.scratch_lease());
        let err = ex
            .apply_core(&mut pass, dl_g, aff_g, None)
            .err()
            .expect("expected Cancelled mid-Phase-2b");
        assert!(matches!(err, Error::Cancelled), "got {err:?}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            5,
            "cancellation hook must fire on the 5th check inside Phase-2b insertions (after physical deletes)"
        );
        drop(pass);
        assert!(
            budget.live_credit() >= ex.bytes(),
            "admitted credit ({}) must cover rolled-back bytes ({})",
            budget.live_credit(),
            ex.bytes()
        );
        budget.abort_pass(ex.bytes());
        assert_eq!(budget.live_credit(), ex.bytes());
        drop(budget.drain_retired());
        drop(budget);
        assert_eq!(pool.granted(), 0);

        ex.assert_invariants();
        let mut after: Vec<_> = ex
            .entries
            .iter()
            .map(|e| (e.row.clone(), e.weight, e.held))
            .collect();
        after.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(after, before_entries);
    }

    // Boundary B: cancel mid-Phase-2a (physical deletion loop) AFTER 460 physical
    // `remove_row` mutations have already executed on `ex`.
    // Phase 1 ticks = 3*1200 + 3*5 + 4*5 = 3635 (3 control checks: 1024, 2048, 3072).
    // Phase 2a = 1200 physical deletion ticks.
    // 4th control check fires at tick 4096 -> Phase 2a del_idx = 4096 - 3636 = 460!
    {
        let mut dl: Changes = Vec::new();
        for entry in ex.entries.iter().take(1200) {
            dl.push((entry.row.clone(), -entry.weight)); // 1,200 deletes
        }
        for entry in ex.entries.iter().skip(1200).take(5) {
            dl.push((entry.row.clone(), 2)); // 5 surviving weight updates
        }
        for i in 0..5i64 {
            let mut r = vec![Id::UNDEF; 2];
            r[p_col] = Id::from_i64(200_000 + i).unwrap();
            r[v_col] = Id::from_i64(i).unwrap();
            dl.push((r.into_boxed_slice(), 1)); // 5 inserts
        }

        let pool = QueryPool::new(16 << 20);
        let before_bytes = ex.bytes();
        let budget = ViewBudget::new(None, Some(pool.work_parent()));
        budget.try_set_state(before_bytes).unwrap();
        let calls = AtomicUsize::new(0);
        let check_fn = || -> Result<()> {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n >= 4 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let vis = Vis::new(None, &snap);
        let mut terms = Terms::default();
        let ctl = Control::none();
        let mut pass = Pass::new(
            snap.clone(),
            Some(snap.clone()),
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &ctl,
            &c.vars,
        );
        let cancellation = sparkles_core::task::Cancellation::from_flags([]);
        pass.budget = Some(budget.handle());
        pass.pool = Some(pool.clone());
        pass.build_checks = Some(BuildChecks {
            check: &check_fn,
            cancellation: &cancellation,
        });
        let dl_g = Guarded::new(dl, pass.scratch_lease());
        let aff_g = Guarded::new(Vec::new(), pass.scratch_lease());
        let err = ex
            .apply_core(&mut pass, dl_g, aff_g, None)
            .err()
            .expect("expected Cancelled mid-Phase-2a physical deletions");
        assert!(matches!(err, Error::Cancelled), "got {err:?}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            4,
            "cancellation hook must fire on the 4th check inside Phase-2a physical deletions"
        );
        drop(pass);
        assert!(
            budget.live_credit() >= ex.bytes(),
            "admitted credit ({}) must cover rolled-back bytes ({})",
            budget.live_credit(),
            ex.bytes()
        );
        budget.abort_pass(ex.bytes());
        assert_eq!(budget.live_credit(), ex.bytes());
        drop(budget.drain_retired());
        drop(budget);
        assert_eq!(pool.granted(), 0);

        ex.assert_invariants();
        let mut after: Vec<_> = ex
            .entries
            .iter()
            .map(|e| (e.row.clone(), e.weight, e.held))
            .collect();
        after.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(after, before_entries);
    }

    // Boundary C: cancel mid-Phase-2c (surviving-row updates) AFTER 5 physical deletions,
    // 5 insertions, AND 450 surviving-row updates have mutated `ex`.
    // Phase 1 ticks = 3*5 + 4*5 + 3*1200 = 3635 (3 control checks).
    // Phase 2a = 5 deletes (3640), Phase 2b = 5 inserts (3645), Phase 2c = 1200 updates.
    // 4th control check fires at tick 4096 -> Phase 2c surv_idx = 4096 - 3646 = 450!
    {
        let mut dl: Changes = Vec::new();
        for entry in ex.entries.iter().take(5) {
            dl.push((entry.row.clone(), -entry.weight)); // 5 deletes
        }
        for entry in ex.entries.iter().skip(5).take(1200) {
            dl.push((entry.row.clone(), 2)); // 1,200 surviving updates
        }
        for i in 0..5i64 {
            let mut r = vec![Id::UNDEF; 2];
            r[p_col] = Id::from_i64(300_000 + i).unwrap();
            r[v_col] = Id::from_i64(i).unwrap();
            dl.push((r.into_boxed_slice(), 1)); // 5 inserts
        }

        let pool = QueryPool::new(16 << 20);
        let before_bytes = ex.bytes();
        let budget = ViewBudget::new(None, Some(pool.work_parent()));
        budget.try_set_state(before_bytes).unwrap();
        let calls = AtomicUsize::new(0);
        let check_fn = || -> Result<()> {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n >= 4 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let vis = Vis::new(None, &snap);
        let mut terms = Terms::default();
        let ctl = Control::none();
        let mut pass = Pass::new(
            snap.clone(),
            Some(snap.clone()),
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &ctl,
            &c.vars,
        );
        let cancellation = sparkles_core::task::Cancellation::from_flags([]);
        pass.budget = Some(budget.handle());
        pass.pool = Some(pool.clone());
        pass.build_checks = Some(BuildChecks {
            check: &check_fn,
            cancellation: &cancellation,
        });
        let dl_g = Guarded::new(dl, pass.scratch_lease());
        let aff_g = Guarded::new(Vec::new(), pass.scratch_lease());
        let err = ex
            .apply_core(&mut pass, dl_g, aff_g, None)
            .err()
            .expect("expected Cancelled mid-Phase-2c surviving updates");
        assert!(matches!(err, Error::Cancelled), "got {err:?}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            4,
            "cancellation hook must fire on the 4th check inside Phase-2c surviving updates"
        );
        drop(pass);
        assert!(
            budget.live_credit() >= ex.bytes(),
            "admitted credit ({}) must cover rolled-back bytes ({})",
            budget.live_credit(),
            ex.bytes()
        );
        budget.abort_pass(ex.bytes());
        assert_eq!(budget.live_credit(), ex.bytes());
        drop(budget.drain_retired());
        drop(budget);
        assert_eq!(pool.granted(), 0);

        ex.assert_invariants();
        let mut after: Vec<_> = ex
            .entries
            .iter()
            .map(|e| (e.row.clone(), e.weight, e.held))
            .collect();
        after.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(after, before_entries);
    }
}

/// Regression test (P2): deleting a key from a full 7-capacity hashbrown table leaves an
/// empty slot (`capacity() - len() == 1`), so inserting a different key must NOT predict a
/// spurious table resize and must succeed under a tight budget that permits only the real
/// allocations (while rejecting an 8th key that genuinely requires resizing).
#[test]
fn exists_indexed_deletion_replacement_reuses_table_capacity_under_tight_budget() {
    let q = "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :gate ?g FILTER(?g > ?v) } }";
    let store = Store::in_memory(StoreOptions::default());
    let mut seed = String::from("INSERT DATA { ");
    for i in 0..7 {
        seed.push_str(&format!(":p{i} :v {i} . "));
    }
    seed.push('}');
    upd(&store, &seed);

    let mut c = build_circuit(&store, q);
    let snap = store.snapshot();
    let ex = find_exists_mut(&mut c.root).expect("ExistsOp");
    ex.assert_invariants();
    assert_eq!(ex.row_index.len(), 7);
    assert_eq!(ex.row_index.capacity(), 7);
    assert_eq!(ex.projections[0].postings.len(), 7);
    assert_eq!(ex.projections[0].postings.capacity(), 7);
    let p_col = if c.vars[ex.inner.schema[0] as usize] == "p" {
        0
    } else {
        1
    };
    let v_col = 1 - p_col;

    // Delete 1 key from the full 7-cap table so len == 6, capacity == 7 (growth_left == 1).
    let victim = ex.entries[0].row.clone();
    ex.remove_row(&victim);
    ex.assert_invariants();
    assert_eq!(ex.row_index.len(), 6);
    assert_eq!(ex.row_index.capacity(), 7);
    assert_eq!(ex.projections[0].postings.len(), 6);
    assert_eq!(ex.projections[0].postings.capacity(), 7);

    let mut replacement = vec![Id::UNDEF; 2];
    replacement[p_col] = Id::from_i64(99_001).unwrap();
    replacement[v_col] = Id::from_i64(42).unwrap();
    let replacement: Row = replacement.into_boxed_slice();

    // `bytes_for_insert` on the 7-cap table (6/7, growth_left == 1) must predict ONLY the
    // 16-byte row payload (NO spurious +928-byte postings resize!).
    let predicted = ex.bytes_for_insert(&replacement);
    assert_eq!(
        predicted,
        ex.bytes() + 16,
        "replacing a deleted slot with growth_left == 1 must not predict a table resize"
    );

    // Now grow to a full 224-capacity (256-bucket) table where a spurious resize to 448-cap
    // would demand ~29 KiB (far exceeding `p.eval`'s ~3 KiB scratch), delete 1 key so
    // `capacity() - len() == 1`, and verify replacement succeeds under `ex.bytes() + 8 KiB`
    // while a genuine resize past 224/224 refuses under the same budget!
    ex.insert_row(victim, 1, false);
    for i in 7..224i64 {
        let mut r = vec![Id::UNDEF; 2];
        r[p_col] = Id::from_i64(10_000 + i).unwrap();
        r[v_col] = Id::from_i64(i).unwrap();
        ex.insert_row(r.into_boxed_slice(), 1, false);
    }
    ex.assert_invariants();
    assert_eq!(ex.projections[0].postings.len(), 224);
    assert_eq!(ex.projections[0].postings.capacity(), 224);

    // Pick a victim (probing on a clone so `ex` stays at 224/224) whose deletion marks the
    // slot empty in both `postings` and `row_index` (`capacity() > len()`).
    let chosen_victim = (0..ex.entries.len())
        .find_map(|candidate_idx| {
            let mut probe = ex.clone();
            let cand = probe.entries[candidate_idx].row.clone();
            probe.remove_row(&cand);
            (probe.projections[0].postings.capacity() > probe.projections[0].postings.len()
                && probe.row_index.capacity() > probe.row_index.len())
            .then_some(cand)
        })
        .expect("expected a deletion leaving growth_left >= 1");

    // 1. Same-delta delete + replacement on the FULL 224/224 table in ONE `apply_core` pass:
    //    Phase 2a deletes `chosen_victim` first, freeing its slot so Phase 2b inserts
    //    `replacement` without triggering a ~29 KiB 448-cap table resize!
    let table_bytes_before = ex.projections[0].postings.allocation_size();
    let row_index_bytes_before = ex.row_index.allocation_size();
    let spurious_resize_bytes = table_bytes_for::<(ProjKey, PostingList)>(448) as u64;
    let tight_limit = ex.bytes() + 8 * 1024;
    assert!(
        tight_limit < ex.bytes() + spurious_resize_bytes,
        "tight limit ({tight_limit}) must reject a spurious 448-cap postings resize (+{spurious_resize_bytes})"
    );

    let pool = QueryPool::new(16 << 20);
    let budget = ViewBudget::new(Some(tight_limit), Some(pool.work_parent()));
    budget.try_set_state(ex.bytes()).unwrap();
    {
        let vis = Vis::new(None, &snap);
        let mut terms = Terms::default();
        let ctl = Control::none();
        let mut pass = Pass::new(
            snap.clone(),
            Some(snap.clone()),
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &ctl,
            &c.vars,
        );
        pass.budget = Some(budget.handle());
        pass.pool = Some(pool.clone());
        let dl_g = Guarded::new(
            vec![(chosen_victim.clone(), -1), (replacement.clone(), 1)],
            pass.scratch_lease(),
        );
        let aff_g = Guarded::new(Vec::new(), pass.scratch_lease());
        let out = ex.apply_core(&mut pass, dl_g, aff_g, None).expect(
            "same-delta deletion + replacement on full 224/224 table must reuse vacated slot",
        );
        drop(out);
        drop(pass);
    }
    assert_eq!(
        ex.projections[0].postings.allocation_size(),
        table_bytes_before,
        "postings table must reuse its existing 224-cap allocation on same-delta replacement"
    );
    assert_eq!(
        ex.row_index.allocation_size(),
        row_index_bytes_before,
        "row_index table must reuse its existing 224-cap allocation on same-delta replacement"
    );
    assert!(ex.find_row(&chosen_victim).is_none());
    assert!(ex.find_row(&replacement).is_some());
    budget.commit_pass(ex.bytes()).unwrap();
    ex.assert_invariants();

    // Now the table is genuinely full (224/224, growth_left == 0). Inserting a 225th distinct
    // key requires a real 448-cap resize and MUST be refused under the same tight headroom!
    let mut overflow_key = vec![Id::UNDEF; 2];
    overflow_key[p_col] = Id::from_i64(99_002).unwrap();
    overflow_key[v_col] = Id::from_i64(43).unwrap();
    let overflow_key: Row = overflow_key.into_boxed_slice();
    assert!(
        ex.bytes_for_insert(&overflow_key) >= ex.bytes() + spurious_resize_bytes,
        "truly full 224/224 table must pre-admit the 448-cap resize"
    );
    {
        let vis = Vis::new(None, &snap);
        let mut terms = Terms::default();
        let ctl = Control::none();
        let mut pass = Pass::new(
            snap.clone(),
            Some(snap.clone()),
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &ctl,
            &c.vars,
        );
        pass.budget = Some(budget.handle());
        pass.pool = Some(pool.clone());
        let dl_g = Guarded::new(vec![(overflow_key, 1)], pass.scratch_lease());
        let aff_g = Guarded::new(Vec::new(), pass.scratch_lease());
        let err = ex
            .apply_core(&mut pass, dl_g, aff_g, None)
            .err()
            .expect("real resize past 224/224 capacity must refuse under tight budget");
        assert!(matches!(err, Error::BudgetExceeded(_)), "got {err:?}");
        drop(pass);
    }
    budget.abort_pass(ex.bytes());
    drop(budget.drain_retired());
    drop(budget);
    assert_eq!(pool.granted(), 0);
    ex.assert_invariants();
}

/// Regression test (P2): annotated consolidation (`consolidate_annotated_to_plain`) and
/// annotated output construction (`ApplyOutput::Annotated`) pre-admit all buffers and
/// unknown Lineage/Why annotations before allocating under both tight local and tight
/// parent `QueryPool` budgets.
#[test]
fn exists_indexed_annotated_consolidate_and_output_pre_admit_under_tight_budget() {
    let q = "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :gate ?g FILTER(?g > ?v) } }";
    let store = Store::in_memory(StoreOptions::default());
    upd(&store, "INSERT DATA { :p0 :gate 99999 . }");
    let snap = store.snapshot();
    let p0_id = snap
        .lookup_term(&Term::NamedNode(
            oxrdf::NamedNode::new("http://ex/p0").unwrap(),
        ))
        .unwrap();

    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();

    for mode in [Provenance::Lineage, Provenance::Why { max_witnesses: 4 }] {
        let mut c = Circuit::new(compile(&parsed, None).unwrap(), None);
        c.set_provenance(mode).unwrap();
        c.build(snap.clone(), &Control::none()).unwrap();
        let ex = find_exists_mut(&mut c.root).expect("ExistsOp");
        let p_col = if c.vars[ex.inner.schema[0] as usize] == "p" {
            0
        } else {
            1
        };
        let v_col = 1 - p_col;

        // Build a large annotated delta with heavy duplicates: 2,000 entries collapsing
        // into 400 unique rows (each with net weight 5), every row matching `:p0 :gate 99999`.
        let make_raw = || -> AChanges {
            let mut raw = Vec::with_capacity(2000);
            for dup in 0..5 {
                for i in 0..400i64 {
                    let mut r = vec![Id::UNDEF; 2];
                    r[p_col] = p0_id;
                    r[v_col] = Id::from_i64(i).unwrap();
                    let _ = dup;
                    raw.push((r.into_boxed_slice(), 1, Ann::unknown(mode, 1)));
                }
            }
            raw
        };

        // 1. Tight local budget refuses mid-consolidation before allocating full map.
        {
            let pool = QueryPool::new(16 << 20);
            let budget = ViewBudget::new(Some(2 * 1024), Some(pool.work_parent()));
            let vis = Vis::new(None, &snap);
            let mut terms = Terms::default();
            let ctl = Control::none();
            let mut pass = Pass::new(
                snap.clone(),
                Some(snap.clone()),
                &[],
                &[],
                &mut terms,
                &vis,
                None,
                &ctl,
                &c.vars,
            );
            pass.prov = mode;
            pass.budget = Some(budget.handle());
            pass.pool = Some(pool.clone());
            let raw = make_raw();
            let raw_lease = pass.scratch_lease();
            let err = ex
                .consolidate_annotated_to_plain(&mut pass, 2, raw, raw_lease)
                .expect_err("expected local BudgetExceeded during annotated consolidation");
            assert!(matches!(err, Error::BudgetExceeded(_)), "got {err:?}");
            drop(pass);
            drop(budget.drain_retired());
            drop(budget);
            assert_eq!(pool.granted(), 0, "local refusal must leak 0 pool credit");
        }

        // 2. Tight parent `QueryPool` budget (no local limit) refuses annotated output
        //    allocation before allocating all unknown Lineage/Why annotations.
        {
            let pool = QueryPool::new(32 * 1024);
            let budget = ViewBudget::new(None, Some(pool.work_parent()));
            let vis = Vis::new(None, &snap);
            let mut terms = Terms::default();
            let ctl = Control::none();
            let mut pass = Pass::new(
                snap.clone(),
                Some(snap.clone()),
                &[],
                &[],
                &mut terms,
                &vis,
                None,
                &ctl,
                &c.vars,
            );
            pass.prov = mode;
            pass.budget = Some(budget.handle());
            pass.pool = Some(pool.clone());
            let raw = make_raw();
            let raw_lease = pass.scratch_lease();
            let res = ex
                .consolidate_annotated_to_plain(&mut pass, 2, raw, raw_lease)
                .and_then(|dl| {
                    let empty = Guarded::new(Vec::new(), pass.scratch_lease());
                    ex.apply_core(&mut pass, dl, empty, Some(mode))
                });
            let err = res
                .err()
                .expect("expected parent QueryPool BudgetExceeded on annotated output/state");
            assert!(matches!(err, Error::BudgetExceeded(_)), "got {err:?}");
            drop(pass);
            budget.abort_pass(ex.bytes());
            drop(budget.drain_retired());
            drop(budget);
            assert_eq!(pool.granted(), 0, "parent refusal must leak 0 pool credit");
            assert_eq!(
                ex.live_rows(),
                0,
                "failed annotated pass must leave state empty"
            );
            ex.assert_invariants();
        }

        // 3. Sufficient budget succeeds, consolidates duplicates to 400 rows of weight 5,
        //    emits unknown annotations, and returns exact 0 credit on drop.
        {
            let pool = QueryPool::new(16 << 20);
            let budget = ViewBudget::new(Some(4 << 20), Some(pool.work_parent()));
            let vis = Vis::new(None, &snap);
            let mut terms = Terms::default();
            let ctl = Control::none();
            let mut pass = Pass::new(
                snap.clone(),
                Some(snap.clone()),
                &[],
                &[],
                &mut terms,
                &vis,
                None,
                &ctl,
                &c.vars,
            );
            pass.prov = mode;
            pass.budget = Some(budget.handle());
            pass.pool = Some(pool.clone());
            let raw = make_raw();
            let raw_lease = pass.scratch_lease();
            let dl = ex
                .consolidate_annotated_to_plain(&mut pass, 2, raw, raw_lease)
                .expect("annotated consolidation must succeed");
            assert_eq!(dl.value.len(), 400);
            assert!(dl.value.iter().all(|(_, w)| *w == 5));
            let empty = Guarded::new(Vec::new(), pass.scratch_lease());
            let out = ex
                .apply_core(&mut pass, dl, empty, Some(mode))
                .expect("annotated apply_core must succeed");
            match out {
                ApplyOutput::Annotated { rows, lease, .. } => {
                    assert_eq!(rows.len(), 400);
                    assert!(rows.iter().all(|(_, w, ann)| *w == 5 && ann.count() == 5));
                    drop(rows);
                    drop(lease);
                }
                ApplyOutput::Plain { .. } => unreachable!(),
            }
            drop(pass);
            budget.commit_pass(ex.bytes()).unwrap();
            ex.assert_invariants();
            drop(budget.drain_retired());
            drop(budget);
            assert_eq!(pool.granted(), 0);
        }
    }
}

/// Regression test (P3): cloning a populated `ExistsOp` whose `PostingList::Many` holds
/// spare capacity recomputes `posting_cap_total` and table capacities so all invariants hold.
#[test]
fn exists_indexed_clone_recomputes_posting_cap_total_with_spare_capacity() {
    let q = "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :gate ?g FILTER(?g > ?v) } }";
    let store = Store::in_memory(StoreOptions::default());
    // 5 rows for :p0 -> PostingList::Many grows to capacity 8.
    upd(
        &store,
        "INSERT DATA {
            :p0 :v 1, 2, 3, 4, 5 .
            :p0 :gate 10 .
        }",
    );
    let mut c = build_circuit(&store, q);
    // Delete 2 rows -> Many holds len 3 with cap 8 (5 spare capacity slots!).
    upd(&store, "DELETE DATA { :p0 :v 4, 5 }");
    advance(&store, &mut c);

    let ex = find_exists(&c.root).expect("ExistsOp");
    ex.assert_invariants();
    assert_eq!(ex.projections[0].posting_cap_total, 8);

    let cloned = ex.clone();
    cloned.assert_invariants();
    assert_eq!(cloned.live_rows(), 3);
    assert!(
        cloned.projections[0].posting_cap_total < ex.projections[0].posting_cap_total,
        "cloned Many vector drops spare capacity and must update posting_cap_total ({} < {})",
        cloned.projections[0].posting_cap_total,
        ex.projections[0].posting_cap_total
    );
}

/// Regression test (Round 2 P2 #3a): annotated singleton handoff transfers the surviving
/// row's payload credit from `raw_lease` into the returned `Guarded` lease before dropping
/// `raw_lease`, avoiding both uncharged live rows and double-charging under tight limits.
#[test]
fn exists_indexed_annotated_singleton_handoff_preserves_credit() {
    let q = "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :gate ?g FILTER(?g > ?v) } }";
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let parsed = sparql::parse_query(&format!("{PREFIX}{q}"), None, &[]).unwrap();

    let row_sz = 16u64;
    let slot_plain = std::mem::size_of::<(Row, i64)>() as u64;
    let slot_ann = std::mem::size_of::<(Row, i64, Ann)>() as u64;

    for mode in [Provenance::Lineage, Provenance::Why { max_witnesses: 4 }] {
        let mut c = Circuit::new(compile(&parsed, None).unwrap(), None);
        c.set_provenance(mode).unwrap();
        c.build(snap.clone(), &Control::none()).unwrap();
        let ex = find_exists(&c.root).expect("ExistsOp");

        let make_row = || -> Row {
            vec![Id::from_i64(1).unwrap(), Id::from_i64(2).unwrap()].into_boxed_slice()
        };

        // 1. Charged `raw_lease` covering `(Row, i64, Ann) + row_sz + ann_bytes`:
        //    local_limit == raw_bytes (strictly < raw_bytes + row_sz + slot_plain).
        //    Transferring `row_sz` before dropping `raw_lease` keeps `r` continuously
        //    charged and succeeds without double-charging!
        {
            let ann = Ann::unknown(mode, 3);
            let raw_bytes = slot_ann + row_sz + ann.bytes();
            assert!(raw_bytes >= slot_plain + row_sz);
            let pool = QueryPool::new(16 << 20);
            let budget = ViewBudget::new(Some(raw_bytes), Some(pool.work_parent()));
            let vis = Vis::new(None, &snap);
            let mut terms = Terms::default();
            let ctl = Control::none();
            let mut pass = Pass::new(
                snap.clone(),
                Some(snap.clone()),
                &[],
                &[],
                &mut terms,
                &vis,
                None,
                &ctl,
                &c.vars,
            );
            pass.prov = mode;
            pass.budget = Some(budget.handle());
            let mut raw_lease = pass.scratch_lease();
            raw_lease.try_set(raw_bytes).unwrap();
            let raw = vec![(make_row(), 3, ann)];

            let dl = ex
                .consolidate_annotated_to_plain(&mut pass, 2, raw, raw_lease)
                .expect("singleton handoff must succeed within raw_bytes limit");
            assert_eq!(dl.value.len(), 1);
            assert_eq!(dl.value[0].1, 3);
            assert_eq!(dl.lease.bytes(), slot_plain + row_sz);
            assert_eq!(budget.live_credit(), slot_plain + row_sz);
            drop(dl);
            drop(pass);
            drop(budget.drain_retired());
            drop(budget);
            assert_eq!(pool.granted(), 0);
        }

        // 2. Tighter limit covering only the transferred `row_sz` (not `slot_plain + row_sz`):
        //    refuses cleanly, drops `r` before releasing credit, and leaks 0 pool credit.
        {
            let pool = QueryPool::new(16 << 20);
            let budget = ViewBudget::new(Some(row_sz), Some(pool.work_parent()));
            let vis = Vis::new(None, &snap);
            let mut terms = Terms::default();
            let ctl = Control::none();
            let mut pass = Pass::new(
                snap.clone(),
                Some(snap.clone()),
                &[],
                &[],
                &mut terms,
                &vis,
                None,
                &ctl,
                &c.vars,
            );
            pass.prov = mode;
            pass.budget = Some(budget.handle());
            let mut raw_lease = pass.scratch_lease();
            raw_lease.try_set(row_sz).unwrap();
            let raw = vec![(make_row(), 3, Ann::unknown(mode, 3))];

            let err = ex
                .consolidate_annotated_to_plain(&mut pass, 2, raw, raw_lease)
                .expect_err("singleton handoff must refuse when slot_plain + row_sz exceeds limit");
            assert!(matches!(err, Error::BudgetExceeded(_)), "got {err:?}");
            assert_eq!(budget.live_credit(), 0);
            drop(pass);
            drop(budget.drain_retired());
            drop(budget);
            assert_eq!(pool.granted(), 0);
        }
    }
}

/// Regression test (Round 2 P2 #3b): `ApplyOutput::push` pre-admits transient old+new Vec
/// backing overlap on moving buffer growth (4 -> 8) and settles immediately to the final
/// buffer capacity after push, for both `Plain` and `Annotated` outputs.
#[test]
fn exists_indexed_apply_output_push_pre_admits_vec_growth_overlap() {
    let store = Store::in_memory(StoreOptions::default());
    let snap = store.snapshot();
    let vis = Vis::new(None, &snap);
    let vars: Vec<String> = vec!["p".into(), "v".into()];
    let row_sz = 16u64;

    let cases: &[(Option<Provenance>, u64, u64)] = &[
        (None, std::mem::size_of::<(Row, i64)>() as u64, 0),
        (
            Some(Provenance::Lineage),
            std::mem::size_of::<(Row, i64, Ann)>() as u64,
            unknown_ann_bytes(Provenance::Lineage),
        ),
        (
            Some(Provenance::Why { max_witnesses: 4 }),
            std::mem::size_of::<(Row, i64, Ann)>() as u64,
            unknown_ann_bytes(Provenance::Why { max_witnesses: 4 }),
        ),
    ];

    for &(prov, slot_sz, ann_sz) in cases {
        let settled_5 = 8 * slot_sz + 5 * row_sz + 5 * ann_sz;
        let peak_4_to_8 = (4 + 8) * slot_sz + 5 * row_sz + 5 * ann_sz;
        assert!(peak_4_to_8 > settled_5);

        // 1. Limit == settled_5 (enough for final 8-cap buffer, NOT transient 4+8 overlap):
        //    pushes 1..=4 succeed, push 5 MUST refuse with BudgetExceeded and keep len == 4!
        {
            let pool = QueryPool::new(16 << 20);
            let budget = ViewBudget::new(Some(settled_5), Some(pool.work_parent()));
            let mut terms = Terms::default();
            let ctl = Control::none();
            let mut pass = Pass::new(
                snap.clone(),
                Some(snap.clone()),
                &[],
                &[],
                &mut terms,
                &vis,
                None,
                &ctl,
                &vars,
            );
            pass.budget = Some(budget.handle());
            let mut output = ApplyOutput::new(&pass, prov);
            for i in 0..4i64 {
                let r = [Id::from_i64(i).unwrap(), Id::from_i64(i).unwrap()];
                output.push(2, &r, 1).expect("first 4 pushes fit in cap 4");
            }
            let r5 = [Id::from_i64(5).unwrap(), Id::from_i64(5).unwrap()];
            let err = output.push(2, &r5, 1).expect_err(
                "5th push growing 4->8 must refuse when transient 4+8 overlap exceeds limit",
            );
            assert!(matches!(err, Error::BudgetExceeded(_)), "got {err:?}");
            match &output {
                ApplyOutput::Plain { rows, .. } => {
                    assert_eq!(rows.len(), 4);
                    assert_eq!(rows.capacity(), 4);
                }
                ApplyOutput::Annotated { rows, .. } => {
                    assert_eq!(rows.len(), 4);
                    assert_eq!(rows.capacity(), 4);
                }
            }
            drop(output);
            drop(pass);
            drop(budget.drain_retired());
            drop(budget);
            assert_eq!(pool.granted(), 0);
        }

        // 2. Limit == peak_4_to_8 (exact transient 4+8 overlap): push 5 succeeds and
        //    immediately settles lease bytes down to `settled_5`.
        {
            let pool = QueryPool::new(16 << 20);
            let budget = ViewBudget::new(Some(peak_4_to_8), Some(pool.work_parent()));
            let mut terms = Terms::default();
            let ctl = Control::none();
            let mut pass = Pass::new(
                snap.clone(),
                Some(snap.clone()),
                &[],
                &[],
                &mut terms,
                &vis,
                None,
                &ctl,
                &vars,
            );
            pass.budget = Some(budget.handle());
            let mut output = ApplyOutput::new(&pass, prov);
            for i in 0..5i64 {
                let r = [Id::from_i64(i).unwrap(), Id::from_i64(i).unwrap()];
                output
                    .push(2, &r, 1)
                    .expect("5th push must succeed when transient 4+8 overlap is admitted");
            }
            match &output {
                ApplyOutput::Plain { rows, lease } => {
                    assert_eq!(rows.len(), 5);
                    assert_eq!(rows.capacity(), 8);
                    assert_eq!(lease.bytes(), settled_5);
                }
                ApplyOutput::Annotated { rows, lease, .. } => {
                    assert_eq!(rows.len(), 5);
                    assert_eq!(rows.capacity(), 8);
                    assert_eq!(lease.bytes(), settled_5);
                }
            }
            assert_eq!(budget.live_credit(), settled_5);
            drop(output);
            drop(pass);
            drop(budget.drain_retired());
            drop(budget);
            assert_eq!(pool.granted(), 0);
        }
    }
}

/// Regression test (Round 2 P2 #4): cloning a tombstoned `ExistsOp` preserves `postings_cap`
/// and `row_index_cap` high-water marks so a subsequent resize on the clone accurately
/// predicts the real next table doubling instead of under-predicting from deflated capacity.
#[test]
fn exists_indexed_clone_preserves_tombstoned_phys_cap() {
    let q = "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :gate ?g FILTER(?g > ?v) } }";
    let store = Store::in_memory(StoreOptions::default());
    let mut c = build_circuit(&store, q);
    let ex = find_exists_mut(&mut c.root).expect("ExistsOp");
    let p_col = if c.vars[ex.inner.schema[0] as usize] == "p" {
        0
    } else {
        1
    };
    let v_col = 1 - p_col;

    // Fill to exact 224/224 distinct keys (`postings_cap == 224`, `row_index_cap == 224`).
    for i in 0..224i64 {
        let mut r = vec![Id::UNDEF; 2];
        r[p_col] = Id::from_i64(10_000 + i).unwrap();
        r[v_col] = Id::from_i64(i).unwrap();
        ex.insert_row(r.into_boxed_slice(), 1, false);
    }
    assert_eq!(ex.projections[0].postings_cap, 224);
    assert_eq!(ex.row_index_cap, 224);

    // Churn delete+insert at full 224/256 load until BOTH `postings` and `row_index`
    // delete a key inside a full 16-slot SIMD group and accumulate tombstones so their
    // `capacity()` drops strictly below 224 while remaining > 112 (above hashbrown's
    // in-place rehash threshold of `full_capacity / 2 = 112`).
    let mut churn_key = 30_000i64;
    for step in 0..500usize {
        if ex.projections[0].postings.capacity() < 224 && ex.row_index.capacity() < 224 {
            break;
        }
        let victim = ex.entries[step % ex.entries.len()].row.clone();
        ex.remove_row(&victim);
        if ex.projections[0].postings.len() < ex.projections[0].postings.capacity()
            && ex.row_index.len() < ex.row_index.capacity()
        {
            let mut r = vec![Id::UNDEF; 2];
            r[p_col] = Id::from_i64(churn_key).unwrap();
            r[v_col] = Id::from_i64(churn_key).unwrap();
            churn_key += 1;
            ex.insert_row(r.into_boxed_slice(), 1, false);
        }
    }
    assert!(
        ex.projections[0].postings.capacity() < 224,
        "expected tombstoned postings.capacity() < 224, got {}",
        ex.projections[0].postings.capacity()
    );
    assert!(
        ex.row_index.capacity() < 224,
        "expected tombstoned row_index.capacity() < 224, got {}",
        ex.row_index.capacity()
    );
    assert_eq!(ex.projections[0].postings_cap, 224);
    assert_eq!(ex.row_index_cap, 224);
    assert!(ex.projections[0].postings.len() > 112);

    // Clone the tombstoned operator: high-water physical capacities MUST stay 224!
    let mut cloned = ex.clone();
    cloned.assert_invariants();
    assert!(cloned.projections[0].postings.capacity() < 224);
    assert_eq!(cloned.projections[0].postings_cap, 224);
    assert!(cloned.row_index.capacity() < 224);
    assert_eq!(cloned.row_index_cap, 224);

    // Fill `cloned` up to `growth_left == 0` on `postings`.
    let mut next_key = 50_000i64;
    while cloned.projections[0].postings.len() < cloned.projections[0].postings.capacity() {
        let mut r = vec![Id::UNDEF; 2];
        r[p_col] = Id::from_i64(next_key).unwrap();
        r[v_col] = Id::from_i64(next_key).unwrap();
        next_key += 1;
        cloned.insert_row(r.into_boxed_slice(), 1, false);
    }
    assert_eq!(
        cloned.projections[0].postings.len(),
        cloned.projections[0].postings.capacity()
    );
    assert!(cloned.projections[0].postings.capacity() < 224);

    // Next insert triggers the real 224 -> 448 table doubling; `bytes_for_insert` MUST
    // predict the full 448-cap allocation (NOT a 224-cap allocation from tombstoned cap!).
    let mut trigger = vec![Id::UNDEF; 2];
    trigger[p_col] = Id::from_i64(next_key).unwrap();
    trigger[v_col] = Id::from_i64(next_key).unwrap();
    let trigger: Row = trigger.into_boxed_slice();
    let before_bytes = cloned.bytes();
    let predicted_peak = cloned.bytes_for_insert(&trigger);
    let expected_448_bytes = table_bytes_for::<(ProjKey, PostingList)>(448) as u64;
    assert!(
        predicted_peak >= before_bytes + expected_448_bytes,
        "cloned tombstoned table must predict full 448-cap resize (+{expected_448_bytes}), got +{}",
        predicted_peak - before_bytes
    );

    cloned.insert_row(trigger, 1, false);
    assert_eq!(
        cloned.projections[0].postings.allocation_size() as u64,
        expected_448_bytes,
        "cloned tombstoned table doubled to exact 448-cap allocation"
    );
    assert!(
        predicted_peak >= cloned.bytes(),
        "predicted_peak ({predicted_peak}) must cover post-resize bytes ({})",
        cloned.bytes()
    );
    cloned.assert_invariants();
}

/// Regression test (Round 3 P1): cloning compacts a 2-row `PostingList::Many` to exact
/// `cap == 2` (8 bytes) and a 3-row posting to `cap == 3` (12 bytes). Cancelling a
/// delete-only pass mid-Phase-2a after downgrading those postings to `One` must restore
/// them within their exact reserved footprint (no `debug_assert!` panic, no over-allocation).
#[test]
fn exists_indexed_rollback_restores_exact_cap2_posting_without_exceeding_budget() {
    use crate::pass::BuildChecks;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let q = "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :gate ?g FILTER(?g > ?v) } }";
    let store = Store::in_memory(StoreOptions::default());
    upd(
        &store,
        "INSERT DATA {
            :p2 :v 1, 2 .
            :p3 :v 1, 2, 3 .
            :p2 :gate 10 .
        }",
    );
    let mut c = build_circuit(&store, q);
    let snap = store.snapshot();
    let ex = find_exists_mut(&mut c.root).expect("ExistsOp");
    let p_col = if c.vars[ex.inner.schema[0] as usize] == "p" {
        0
    } else {
        1
    };
    let v_col = 1 - p_col;
    let p2_id = snap
        .lookup_term(&Term::NamedNode(
            oxrdf::NamedNode::new("http://ex/p2").unwrap(),
        ))
        .unwrap();
    let p3_id = snap
        .lookup_term(&Term::NamedNode(
            oxrdf::NamedNode::new("http://ex/p3").unwrap(),
        ))
        .unwrap();

    // Add 1,300 extra single-row keys so a 1,200-delete delete-only pass crosses the
    // 1,024-tick boundary mid-Phase-2a (physical deletion loop).
    for i in 0..1300i64 {
        let mut r = vec![Id::UNDEF; 2];
        r[p_col] = Id::from_i64(50_000 + i).unwrap();
        r[v_col] = Id::from_i64(i).unwrap();
        ex.insert_row(r.into_boxed_slice(), 1, false);
    }
    ex.assert_invariants();

    let p2_key = ex.projections[0]
        .key_and_mask(&{
            let mut r = [Id::UNDEF; 2];
            r[p_col] = p2_id;
            r
        })
        .0;
    let p3_key = ex.projections[0]
        .key_and_mask(&{
            let mut r = [Id::UNDEF; 2];
            r[p_col] = p3_id;
            r
        })
        .0;

    // Clone compacts :p2 from cap 4 -> exact cap 2 (8 B) and :p3 from cap 4 -> exact cap 3 (12 B).
    let mut cloned = ex.clone();
    cloned.assert_invariants();
    match cloned.projections[0].postings.get(&p2_key) {
        Some(PostingList::Many(v)) => {
            assert_eq!(v.len(), 2);
            assert_eq!(v.capacity(), 2);
        }
        other => panic!("expected cloned :p2 Many(len=2, cap=2), got {other:?}"),
    }
    match cloned.projections[0].postings.get(&p3_key) {
        Some(PostingList::Many(v)) => {
            assert_eq!(v.len(), 3);
            assert_eq!(v.capacity(), 3);
        }
        other => panic!("expected cloned :p3 Many(len=3, cap=3), got {other:?}"),
    }

    let before_entries: Vec<(Row, i64, bool)> = {
        let mut v: Vec<_> = cloned
            .entries
            .iter()
            .map(|e| (e.row.clone(), e.weight, e.held))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    };
    let p2_row = cloned
        .entries
        .iter()
        .find(|e| e.row[p_col] == p2_id)
        .unwrap()
        .row
        .clone();
    let p3_rows: Vec<Row> = cloned
        .entries
        .iter()
        .filter(|e| e.row[p_col] == p3_id)
        .take(2)
        .map(|e| e.row.clone())
        .collect();
    let filler_rows: Vec<Row> = cloned
        .entries
        .iter()
        .filter(|e| e.row[p_col] != p2_id && e.row[p_col] != p3_id)
        .take(1199)
        .map(|e| e.row.clone())
        .collect();

    // Case 1: delete-only pass downgrading ONLY :p2 (cap=2 -> One, freeing 8 B) plus 1,199
    // single-row deletes; cancels at 4th control check (tick 4096 -> del_idx 495 in Phase 2a).
    // Directly exercises `insert_for_rollback`'s exact `Vec::with_capacity(2)`.
    {
        let mut dl: Changes = Vec::with_capacity(1200);
        dl.push((p2_row.clone(), -1));
        for r in &filler_rows {
            dl.push((r.clone(), -1));
        }

        let pool = QueryPool::new(16 << 20);
        let before_bytes = cloned.bytes();
        let budget = ViewBudget::new(None, Some(pool.work_parent()));
        budget.try_set_state(before_bytes).unwrap();
        let calls = AtomicUsize::new(0);
        let check_fn = || -> Result<()> {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n >= 4 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let vis = Vis::new(None, &snap);
        let mut terms = Terms::default();
        let ctl = Control::none();
        let mut pass = Pass::new(
            snap.clone(),
            Some(snap.clone()),
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &ctl,
            &c.vars,
        );
        let cancellation = sparkles_core::task::Cancellation::from_flags([]);
        pass.budget = Some(budget.handle());
        pass.pool = Some(pool.clone());
        pass.build_checks = Some(BuildChecks {
            check: &check_fn,
            cancellation: &cancellation,
        });
        let dl_g = Guarded::new(dl, pass.scratch_lease());
        let aff_g = Guarded::new(Vec::new(), pass.scratch_lease());
        let err = cloned
            .apply_core(&mut pass, dl_g, aff_g, None)
            .err()
            .expect("expected Cancelled mid-Phase-2a after downgrading cap=2 posting");
        assert!(matches!(err, Error::Cancelled), "got {err:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        drop(pass);

        assert_eq!(
            cloned.bytes(),
            before_bytes,
            "restored cap=2 posting must stay within exact 8-byte reserved footprint"
        );
        assert!(
            budget.live_credit() >= cloned.bytes(),
            "admitted credit ({}) must cover restored state ({})",
            budget.live_credit(),
            cloned.bytes()
        );
        budget.abort_pass(cloned.bytes());
        assert_eq!(budget.live_credit(), cloned.bytes());
        drop(budget.drain_retired());
        drop(budget);
        assert_eq!(pool.granted(), 0);

        match cloned.projections[0].postings.get(&p2_key) {
            Some(PostingList::Many(v)) => {
                assert_eq!(v.len(), 2);
                assert_eq!(v.capacity(), 2);
            }
            other => panic!("expected restored :p2 Many(len=2, cap=2), got {other:?}"),
        }
        cloned.assert_invariants();
        let mut after: Vec<_> = cloned
            .entries
            .iter()
            .map(|e| (e.row.clone(), e.weight, e.held))
            .collect();
        after.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(after, before_entries);
    }

    // Case 2: delete-only pass downgrading BOTH :p2 (cap=2 -> One) and :p3 (cap=3 -> One,
    // deleting 2 of 3 rows) plus 1,197 single-row deletes; exercises `insert_for_rollback`
    // followed by `rebuild_in_place` restoring exact cap=3 without exceeding admitted bytes.
    {
        let mut dl: Changes = Vec::with_capacity(1200);
        dl.push((p2_row, -1));
        for r in &p3_rows {
            dl.push((r.clone(), -1));
        }
        for r in filler_rows.iter().take(1197) {
            dl.push((r.clone(), -1));
        }

        let pool = QueryPool::new(16 << 20);
        let before_bytes = cloned.bytes();
        let budget = ViewBudget::new(None, Some(pool.work_parent()));
        budget.try_set_state(before_bytes).unwrap();
        let calls = AtomicUsize::new(0);
        let check_fn = || -> Result<()> {
            let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
            if n >= 4 {
                Err(Error::Cancelled)
            } else {
                Ok(())
            }
        };
        let vis = Vis::new(None, &snap);
        let mut terms = Terms::default();
        let ctl = Control::none();
        let mut pass = Pass::new(
            snap.clone(),
            Some(snap.clone()),
            &[],
            &[],
            &mut terms,
            &vis,
            None,
            &ctl,
            &c.vars,
        );
        let cancellation = sparkles_core::task::Cancellation::from_flags([]);
        pass.budget = Some(budget.handle());
        pass.pool = Some(pool.clone());
        pass.build_checks = Some(BuildChecks {
            check: &check_fn,
            cancellation: &cancellation,
        });
        let dl_g = Guarded::new(dl, pass.scratch_lease());
        let aff_g = Guarded::new(Vec::new(), pass.scratch_lease());
        let err = cloned
            .apply_core(&mut pass, dl_g, aff_g, None)
            .err()
            .expect("expected Cancelled mid-Phase-2a after downgrading cap=2 and cap=3 postings");
        assert!(matches!(err, Error::Cancelled), "got {err:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 4);
        drop(pass);

        assert!(
            cloned.bytes() <= before_bytes,
            "restored cap=2 & cap=3 postings ({}) must not exceed pre-pass bytes ({before_bytes})",
            cloned.bytes()
        );
        assert!(budget.live_credit() >= cloned.bytes());
        budget.abort_pass(cloned.bytes());
        assert_eq!(budget.live_credit(), cloned.bytes());
        drop(budget.drain_retired());
        drop(budget);
        assert_eq!(pool.granted(), 0);

        match cloned.projections[0].postings.get(&p2_key) {
            Some(PostingList::Many(v)) => {
                assert_eq!(v.len(), 2);
                assert_eq!(v.capacity(), 2);
            }
            other => panic!("expected restored :p2 Many(len=2, cap=2), got {other:?}"),
        }
        match cloned.projections[0].postings.get(&p3_key) {
            Some(PostingList::Many(v)) => {
                assert_eq!(v.len(), 3);
                assert_eq!(v.capacity(), 3);
            }
            other => panic!("expected restored :p3 Many(len=3, cap=3), got {other:?}"),
        }
        cloned.assert_invariants();
        let mut after: Vec<_> = cloned
            .entries
            .iter()
            .map(|e| (e.row.clone(), e.weight, e.held))
            .collect();
        after.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(after, before_entries);
    }
}

/// Randomized differential history mixing left/right inserts and deletes with partially
/// unbound `OPTIONAL` rows and multiple correlated `EXISTS` probes.
#[test]
fn exists_indexed_randomized_differential_history() {
    use rand::rngs::StdRng;
    use rand::{RngExt, SeedableRng};

    let queries = [
        "SELECT ?s ?a ?b WHERE {
            ?s :row true
            OPTIONAL { ?s :a ?a }
            OPTIONAL { ?s :b ?b }
            FILTER(EXISTS { ?a :link ?b FILTER(BOUND(?s)) } || EXISTS { ?a :tag ?t FILTER(?t > 2) })
        }",
        "SELECT ?s ?a ?b WHERE {
            ?s :row true
            OPTIONAL { ?s :a ?a }
            OPTIONAL { ?s :b ?b }
            FILTER NOT EXISTS { ?a :link ?b FILTER(BOUND(?a) || BOUND(?b)) }
        }",
    ];

    let store = Store::in_memory(StoreOptions::default());
    let mut circuits: Vec<Circuit> = queries
        .iter()
        .map(|q| {
            let c = build_circuit(&store, q);
            assert!(find_exists(&c.root).expect("ExistsOp").scoped());
            c
        })
        .collect();

    let mut rng = StdRng::seed_from_u64(0xE115_7508);
    let mut live_triples: Vec<String> = Vec::new();
    let pool_triples: Vec<String> = {
        let mut t = Vec::new();
        for s in 0..8 {
            t.push(format!(":s{s} :row true"));
            for a in 0..4 {
                t.push(format!(":s{s} :a :a{a}"));
            }
            for b in 0..4 {
                t.push(format!(":s{s} :b :b{b}"));
            }
        }
        for a in 0..4 {
            for b in 0..4 {
                t.push(format!(":a{a} :link :b{b}"));
            }
            for v in 1..=4 {
                t.push(format!(":a{a} :tag {v}"));
            }
        }
        t
    };

    for step_idx in 0..60 {
        let mut ins = Vec::new();
        let mut del = Vec::new();
        let ops = rng.random_range(1..=6);
        for _ in 0..ops {
            if !live_triples.is_empty() && rng.random_bool(0.45) {
                let idx = rng.random_range(0..live_triples.len());
                del.push(live_triples.swap_remove(idx));
            } else {
                let cand = pool_triples[rng.random_range(0..pool_triples.len())].clone();
                if !live_triples.contains(&cand) {
                    live_triples.push(cand.clone());
                    ins.push(cand);
                }
            }
        }
        let mut stmt = String::new();
        if !del.is_empty() {
            stmt.push_str(&format!("DELETE DATA {{ {} }}", del.join(" . ")));
        }
        if !ins.is_empty() {
            if !stmt.is_empty() {
                stmt.push_str(" ; ");
            }
            stmt.push_str(&format!("INSERT DATA {{ {} }}", ins.join(" . ")));
        }
        if stmt.is_empty() {
            continue;
        }
        upd(&store, &stmt);
        for (c, q) in circuits.iter_mut().zip(&queries) {
            advance(&store, c);
            assert_matches_oracle(&store, c, q, &format!("rand step {step_idx}"));
        }
    }
}

#[test]
fn reverse_anchor_tracks_both_sides_of_a_multi_hop_edit() {
    let store = Store::in_memory(StoreOptions::default());
    upd(
        &store,
        "INSERT DATA { :a :v 1 . :b :v 2 . :c :v 3 . :a :knows :x . :x :via :y . :y :age 4 }",
    );
    let q = "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :knows ?x . ?x :via ?y . ?y :age ?b FILTER(?b > ?v) } }";
    let mut c = build_circuit(&store, q);
    for (edit, expected) in [
        ("DELETE DATA { :y :age 4 }", 1),
        ("INSERT DATA { :other :age 7 }", 0),
        ("INSERT DATA { :x :via :other }", 1),
        ("DELETE DATA { :x :via :other . :other :age 7 }", 1),
    ] {
        upd(&store, edit);
        advance(&store, &mut c);
        assert_matches_oracle(&store, &c, q, edit);
        assert_eq!(find_exists(&c.root).unwrap().last_inspected(), expected);
    }
}

#[test]
fn extrema_preserve_equal_supports_empty_groups_and_mixed_domains() {
    let store = Store::in_memory(StoreOptions::default());
    upd(
        &store,
        "INSERT DATA { :a :v 2, 3 . :a :knows :x, :y . :x :age 3 . :y :age 3 }",
    );
    let queries=[">",">=","<","<="].map(|op|format!("SELECT ?p ?v WHERE {{ ?p :v ?v FILTER EXISTS {{ ?p :knows ?x . ?x :age ?b FILTER(?b {op} ?v) }} }}"));
    let mut circuits = queries.each_ref().map(|q| build_circuit(&store, q));
    for edit in [
        "DELETE DATA { :y :age 3 }",
        "DELETE DATA { :x :age 3 }",
        "INSERT DATA { :x :age 2.5 . :y :age \"bad\" }",
        "INSERT DATA { :x :age 1 }",
    ] {
        upd(&store, edit);
        for (c, q) in circuits.iter_mut().zip(&queries) {
            advance(&store, c);
            assert_matches_oracle(&store, c, q, edit);
        }
    }
}
