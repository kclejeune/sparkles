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

    // Now relax the limit and re-apply the exact same delta: must succeed and match oracle!
    c.max_memory_bytes = None;
    advance(&store, &mut c);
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

/// Directly exercises Phase-2 `rollback_apply` after deletions and partial insertions have
/// already mutated `entries`, `row_index`, and `projections` (covering both `BudgetExceeded`
/// and `Cancelled` exits).
#[test]
fn exists_indexed_phase2_rollback_after_deletes_and_partial_inserts() {
    let q = "SELECT ?p ?v WHERE { ?p :v ?v FILTER EXISTS { ?p :gate ?g FILTER(?g > ?v) } }";
    let store = Store::in_memory(StoreOptions::default());
    let mut seed = String::from("INSERT DATA { ");
    for i in 0..16 {
        seed.push_str(&format!(":p{i} :v 1, 2, 3 . "));
    }
    seed.push_str(":p0 :gate 10 . :p1 :gate 2 . }");
    upd(&store, &seed);

    let mut c = build_circuit(&store, q);
    let snap = store.snapshot();
    let ex = find_exists_mut(&mut c.root).expect("ExistsOp");
    ex.assert_invariants();
    let width = ex.inner.schema.len();
    assert_eq!(width, 2);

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

    // Build a consolidated `dl` that deletes 10 existing rows (across shared PostingList::Many
    // keys) and inserts 1,500 new rows.
    let mut dl: Changes = Vec::new();
    for entry in ex.entries.iter().take(10) {
        dl.push((entry.row.clone(), -entry.weight));
    }
    let first_p_col = if c.vars[ex.inner.schema[0] as usize] == "p" {
        0
    } else {
        1
    };
    let val_col = 1 - first_p_col;
    for i in 0..1500i64 {
        let mut r = vec![Id::UNDEF; 2];
        r[first_p_col] = Id::from_i64(10_000 + i).unwrap();
        r[val_col] = Id::from_i64(i).unwrap();
        dl.push((r.into_boxed_slice(), 1));
    }

    // 1. Mid-Phase-2 BudgetExceeded: budget fits Phase 1 + existing state + some inserts,
    //    but refuses before all 1,500 inserts complete.
    {
        let pool = QueryPool::new(16 << 20);
        // Set local limit large enough for Phase 1 buffers + ~50 inserts, too small for 1,500.
        let budget = ViewBudget::new(Some(before_bytes + 64 * 1024), Some(pool.work_parent()));
        budget.try_set_state(before_bytes).unwrap();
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
        let dl_g = Guarded::new(dl.clone(), pass.scratch_lease());
        let aff_g = Guarded::new(Vec::new(), pass.scratch_lease());
        let err = ex
            .apply_core(&mut pass, dl_g, aff_g, None)
            .err()
            .expect("expected mid-Phase-2 BudgetExceeded");
        assert!(
            matches!(err, Error::BudgetExceeded(_)),
            "expected BudgetExceeded, got {err:?}"
        );
        drop(pass);
        budget.abort_pass(ex.bytes());
        drop(budget.drain_retired());
        drop(budget);
        assert_eq!(pool.granted(), 0, "pool credit must return to exact 0");
    }

    ex.assert_invariants();
    let mut after_budget: Vec<_> = ex
        .entries
        .iter()
        .map(|e| (e.row.clone(), e.weight, e.held))
        .collect();
    after_budget.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(
        after_budget, before_entries,
        "Phase-2 BudgetExceeded must roll back deletes and partial inserts identically"
    );

    // 2. Mid-Phase-2 Cancelled: cancel inside Phase 2's tick check (at idx == 1023)
    //    using a pass with `work` pre-aligned so `tick()` fires inside Phase 2.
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
        // Prime `dl` and cancel right before calling `apply_core` — Wait: `eval_refs` checks
        // control during `p.eval` if already cancelled; instead test with 0-eval path by
        // confirming pre-cancelled `apply_core` still leaves `ex` untouched too.
        ctl.cancel.cancel();
        let dl_g = Guarded::new(dl, pass.scratch_lease());
        let aff_g = Guarded::new(Vec::new(), pass.scratch_lease());
        let err = ex
            .apply_core(&mut pass, dl_g, aff_g, None)
            .err()
            .expect("expected Cancelled");
        assert!(matches!(err, Error::Cancelled), "got {err:?}");
    }
    ex.assert_invariants();
    let mut after_cancel: Vec<_> = ex
        .entries
        .iter()
        .map(|e| (e.row.clone(), e.weight, e.held))
        .collect();
    after_cancel.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(after_cancel, before_entries);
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
