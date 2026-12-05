//! Exact stored-fact resolution: retained commits by branch identity, upstream
//! fallback for starting commits, non-disclosing refusals, anchors and limits.

use super::*;
use crate::access::{GraphRule, Graphs, Protection, Rule, TripleRules};
use crate::branch::{BranchOptions, CommitRef, DeleteOptions};
use crate::evidence::resolve::check_anchor;
use crate::history::Retention;
use crate::store::StoreOptions;
use oxrdf::{BlankNode, Literal};
use std::sync::atomic::AtomicBool;

const G: &str = "urn:g";

fn upd(s: &Store, u: &str) {
    crate::sparql::update::update(s, u, &crate::sparql::QueryOptions::default()).unwrap();
}

fn iri(s: &str) -> NamedNode {
    NamedNode::new(s).unwrap()
}

fn triple(s: &str, p: &str, o: Term) -> Triple {
    Triple::new(iri(s), iri(p), o)
}

fn fact(store: &Store, branch: Uuid, commit: u64, graph: Option<&str>, t: Triple) -> StoredFactRef {
    StoredFactRef {
        dataset: store.dataset_id(),
        branch,
        commit,
        graph: match graph {
            None => GraphIdentity::Default,
            Some(g) => GraphIdentity::Named(iri(g)),
        },
        expected: t,
        anchor: None,
    }
}

fn all() -> Arc<GraphAccess> {
    Arc::new(GraphAccess::all())
}

fn resolver() -> Resolver {
    Resolver::new(Control::none(), MEMORY_BYTES).unwrap()
}

#[track_caller]
fn code<T: std::fmt::Debug>(r: Result<T>) -> String {
    match r {
        Err(e) => e.code().to_string(),
        Ok(v) => panic!("verified: {v:?}"),
    }
}

#[track_caller]
fn message<T: std::fmt::Debug>(r: Result<T>) -> String {
    match r {
        Err(e) => e.to_string(),
        Ok(v) => panic!("verified: {v:?}"),
    }
}

fn ab() -> Triple {
    triple("urn:a", "urn:p", Term::NamedNode(iri("urn:b")))
}

/// A persistent dataset with `<urn:a> <urn:p> <urn:b>` in graph G at commit 1, removed
/// at commit 2.
fn setup() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(&dir.path().join("ds"), StoreOptions::default()).unwrap();
    upd(
        &s,
        &format!("INSERT DATA {{ GRAPH <{G}> {{ <urn:a> <urn:p> <urn:b> }} }}"),
    );
    upd(
        &s,
        &format!("DELETE DATA {{ GRAPH <{G}> {{ <urn:a> <urn:p> <urn:b> }} }}"),
    );
    assert_eq!(s.head_commit().seq, 2);
    (dir, s)
}

#[test]
fn a_fact_resolves_at_its_exact_commit_and_never_at_the_head() {
    let (_dir, s) = setup();
    let main = s.dataset_id();
    let mut r = resolver();
    let v = r
        .stored_fact("r1", &s, Some(&all()), &fact(&s, main, 1, Some(G), ab()))
        .unwrap();
    assert_eq!((v.commit, v.served_by, v.reifier), (1, main, None));
    // gone at the head, and not looked up there
    assert_eq!(
        code(r.stored_fact("r2", &s, Some(&all()), &fact(&s, main, 2, Some(G), ab()))),
        "evidence-unavailable"
    );
    // present at the head of a later commit but not at the referenced one
    upd(
        &s,
        &format!("INSERT DATA {{ GRAPH <{G}> {{ <urn:a> <urn:p> <urn:b> }} }}"),
    );
    assert_eq!(
        code(r.stored_fact("r3", &s, Some(&all()), &fact(&s, main, 2, Some(G), ab()))),
        "evidence-unavailable"
    );
    // the default graph is not the named graph
    assert_eq!(
        code(r.stored_fact("r4", &s, Some(&all()), &fact(&s, main, 1, None, ab()))),
        "evidence-unavailable"
    );
    // a commit that does not exist yet
    assert_eq!(
        code(r.stored_fact("r5", &s, Some(&all()), &fact(&s, main, 99, Some(G), ab()))),
        "evidence-unavailable"
    );
}

#[test]
fn hidden_and_missing_references_answer_alike() {
    let (_dir, s) = setup();
    let main = s.dataset_id();
    let mut r = resolver();
    let missing = message(r.stored_fact(
        "r",
        &s,
        Some(&all()),
        &fact(&s, main, 1, Some("urn:other"), ab()),
    ));
    // no access to the dataset or branch at all
    let denied = message(r.stored_fact("r", &s, None, &fact(&s, main, 1, Some(G), ab())));
    // the graph is not readable
    let other = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["urn:other"], &[])),
        Graphs::none(),
    ));
    let graph = message(r.stored_fact("r", &s, Some(&other), &fact(&s, main, 1, Some(G), ab())));
    // a branch identity this dataset does not know
    let branch = message(r.stored_fact(
        "r",
        &s,
        Some(&all()),
        &fact(&s, Uuid::from_u128(7), 1, Some(G), ab()),
    ));
    // another dataset's identity
    let mut foreign = fact(&s, main, 1, Some(G), ab());
    foreign.dataset = Uuid::from_u128(9);
    let dataset = message(r.stored_fact("r", &s, Some(&all()), &foreign));
    assert_eq!(missing, "evidence reference `r` is unavailable");
    for m in [denied, graph, branch, dataset] {
        assert_eq!(m, missing);
    }
}

#[test]
fn a_triple_protection_hides_the_fact() {
    let (_dir, s) = setup();
    let main = s.dataset_id();
    let protection = Protection {
        name: "secret".into(),
        predicates: Some(vec!["urn:p".into()]),
        classes: None,
        subclasses: false,
        graphs: None,
        pattern: None,
        prefixes: Default::default(),
        hide_inferences: false,
    };
    let rules = TripleRules {
        rules: vec![Rule {
            protection: Arc::new(protection),
            read: Graphs::none(),
            write: Graphs::none(),
        }],
        caller: Default::default(),
        limits: Default::default(),
    };
    let masked = Arc::new(GraphAccess::with_triples(Graphs::All, Graphs::All, rules));
    let mut r = resolver();
    assert_eq!(
        code(r.stored_fact("r", &s, Some(&masked), &fact(&s, main, 1, Some(G), ab()))),
        "evidence-unavailable"
    );
    // a second policy for the same commit gets its own view
    r.stored_fact("r", &s, Some(&all()), &fact(&s, main, 1, Some(G), ab()))
        .unwrap();
    let mut r = resolver();
    r.stored_fact("r", &s, Some(&all()), &fact(&s, main, 1, Some(G), ab()))
        .unwrap();
}

#[test]
fn branches_resolve_by_identity_and_starting_commits_by_their_upstream() {
    let (_dir, s) = setup();
    let main = s.dataset_id();
    let dev = s.create_branch("dev", &BranchOptions::default()).unwrap();
    let b = s.branch("dev").unwrap();
    upd(&b, "INSERT DATA { <urn:c> <urn:p> <urn:d> }");
    let cd = triple("urn:c", "urn:p", Term::NamedNode(iri("urn:d")));
    let head = b.head_commit().seq;
    drop(b);
    let mut r = resolver();
    // a commit at or below the starting point is served by main
    let v = r
        .stored_fact("r", &s, Some(&all()), &fact(&s, dev.id, 1, Some(G), ab()))
        .unwrap();
    assert_eq!((v.branch, v.served_by), (dev.id, main));
    let v = r
        .stored_fact(
            "r",
            &s,
            Some(&all()),
            &fact(&s, dev.id, head, None, cd.clone()),
        )
        .unwrap();
    assert_eq!(v.served_by, dev.id);
    // main never sees the branch's commit
    assert_eq!(
        code(r.stored_fact(
            "r",
            &s,
            Some(&all()),
            &fact(&s, main, head, None, cd.clone())
        )),
        "evidence-unavailable"
    );
    // a rename keeps the identity
    s.rename_branch("dev", "renamed").unwrap();
    let mut r = resolver();
    r.stored_fact(
        "r",
        &s,
        Some(&all()),
        &fact(&s, dev.id, head, None, cd.clone()),
    )
    .unwrap();
    // a deleted branch and a recreated name do not resolve the old identity
    s.delete_branch_with(
        "renamed",
        &DeleteOptions {
            force: true,
            ..Default::default()
        },
    )
    .unwrap();
    let again = s
        .create_branch("renamed", &BranchOptions::default())
        .unwrap();
    assert_ne!(again.id, dev.id);
    let mut r = resolver();
    assert_eq!(
        code(r.stored_fact("r", &s, Some(&all()), &fact(&s, dev.id, head, None, cd))),
        "evidence-unavailable"
    );
    // a branch store is not the main store that resolves identities
    let b = s.branch("renamed").unwrap();
    assert_eq!(
        code(r.stored_fact("r", &b, Some(&all()), &fact(&s, main, 1, Some(G), ab()))),
        "evidence-unavailable"
    );
}

#[test]
fn a_held_starting_commit_resolves_after_its_history_is_trimmed() {
    let (_dir, s) = setup();
    let dev = s.create_branch("dev", &BranchOptions::default()).unwrap();
    let held = CommitRef {
        branch_id: dev.id,
        seq: 1,
    };
    s.acquire_hold(OwnerKind::Evidence, Uuid::from_u128(1), &[held])
        .unwrap();
    s.set_retention(Retention {
        keep_commits: Some(1),
        keep_age_ms: None,
        max_bytes: None,
    })
    .unwrap();
    for n in 0..3 {
        let b = s.branch("dev").unwrap();
        upd(&b, &format!("INSERT DATA {{ <urn:x> <urn:p> {n} }}"));
        b.compact().unwrap();
        upd(&s, &format!("INSERT DATA {{ <urn:y> <urn:p> {n} }}"));
        s.compact().unwrap();
    }
    let mut r = resolver();
    let v = r
        .stored_fact("r", &s, Some(&all()), &fact(&s, dev.id, 1, Some(G), ab()))
        .unwrap();
    assert_eq!(v.served_by, s.dataset_id());
    // an unheld commit of the same age is gone, and answers as unavailable
    assert_eq!(
        code(r.stored_fact(
            "r",
            &s,
            Some(&all()),
            &fact(&s, s.dataset_id(), 2, Some(G), ab())
        )),
        "evidence-unavailable"
    );
}

#[test]
fn blank_nodes_need_a_stable_reifier() {
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        &format!(
            "PREFIX rdf: <http://www.w3.org/1999/02/22-rdf-syntax-ns#>
             INSERT DATA {{ GRAPH <{G}> {{
               _:x <urn:p> \"v\" .
               <urn:r> rdf:reifies <<( _:x <urn:p> \"v\" )>> .
               <urn:a> <urn:p> <urn:b> .
               <urn:ra> rdf:reifies <<( <urn:a> <urn:p> <urn:b> )>> .
               <urn:two> rdf:reifies <<( <urn:a> <urn:p> <urn:b> )>> , <<( _:x <urn:p> \"v\" )>> .
             }} }}"
        ),
    );
    let main = s.dataset_id();
    let commit = s.head_commit().seq;
    let blank = Triple::new(
        BlankNode::new("caller").unwrap(),
        iri("urn:p"),
        Literal::new_simple_literal("v"),
    );
    let mut r = resolver();
    let mut f = fact(&s, main, commit, Some(G), blank.clone());
    // refused before any read, even without access
    assert_eq!(
        code(r.stored_fact("r", &s, None, &f)),
        "unanchored-evidence"
    );
    f.anchor = Some(BlankAnchor::ImportMap(iri("urn:map")));
    assert_eq!(
        code(r.stored_fact("r", &s, None, &f)),
        "unanchored-evidence"
    );
    f.anchor = Some(BlankAnchor::Reifier(iri("urn:r")));
    let v = r.stored_fact("r", &s, Some(&all()), &f).unwrap();
    assert_eq!(v.reifier, Some(iri("urn:r")));
    // a reifier of another triple does not anchor this one
    f.anchor = Some(BlankAnchor::Reifier(iri("urn:ra")));
    assert_eq!(
        code(r.stored_fact("r", &s, Some(&all()), &f)),
        "evidence-unavailable"
    );
    // a reifier of two triples is ambiguous
    f.anchor = Some(BlankAnchor::Reifier(iri("urn:two")));
    assert_eq!(
        code(r.stored_fact("r", &s, Some(&all()), &f)),
        "unanchored-evidence"
    );
    // a ground fact with a reifier checks the reifier too
    let mut g = fact(&s, main, commit, Some(G), ab());
    g.anchor = Some(BlankAnchor::Reifier(iri("urn:ra")));
    r.stored_fact("r", &s, Some(&all()), &g).unwrap();
    g.anchor = Some(BlankAnchor::Reifier(iri("urn:r")));
    assert_eq!(
        code(r.stored_fact("r", &s, Some(&all()), &g)),
        "evidence-unavailable"
    );
    // a blank node repeated in the expected triple must be repeated in the stored one
    assert!(!isomorphic(
        &Triple::new(
            BlankNode::new("a").unwrap(),
            iri("urn:p"),
            BlankNode::new("a").unwrap()
        ),
        &Triple::new(
            BlankNode::new("a").unwrap(),
            iri("urn:p"),
            BlankNode::new("b").unwrap()
        ),
    ));
}

#[test]
fn literals_and_triple_terms_are_looked_up_exactly() {
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "INSERT DATA { <urn:a> <urn:n> 42 . <urn:a> <urn:t> \"x\"@en . <urn:a> <urn:q> <<( <urn:a> <urn:n> 42 )>> }",
    );
    let main = s.dataset_id();
    let c = s.head_commit().seq;
    let mut r = resolver();
    let int = |v: &str| Term::Literal(Literal::new_typed_literal(v, iri(XSD_INTEGER)));
    r.stored_fact(
        "r",
        &s,
        Some(&all()),
        &fact(&s, main, c, None, triple("urn:a", "urn:n", int("42"))),
    )
    .unwrap();
    assert_eq!(
        code(r.stored_fact(
            "r",
            &s,
            Some(&all()),
            &fact(&s, main, c, None, triple("urn:a", "urn:n", int("43")))
        )),
        "evidence-unavailable"
    );
    let en = Term::Literal(Literal::new_language_tagged_literal("x", "en").unwrap());
    r.stored_fact(
        "r",
        &s,
        Some(&all()),
        &fact(&s, main, c, None, triple("urn:a", "urn:t", en)),
    )
    .unwrap();
    let plain = Term::Literal(Literal::new_simple_literal("x"));
    assert_eq!(
        code(r.stored_fact(
            "r",
            &s,
            Some(&all()),
            &fact(&s, main, c, None, triple("urn:a", "urn:t", plain))
        )),
        "evidence-unavailable"
    );
    let quoted = Term::Triple(Box::new(triple("urn:a", "urn:n", int("42"))));
    r.stored_fact(
        "r",
        &s,
        Some(&all()),
        &fact(&s, main, c, None, triple("urn:a", "urn:q", quoted)),
    )
    .unwrap();
}

#[test]
fn limits_and_controls_refuse_without_a_verdict() {
    let (_dir, s) = setup();
    let main = s.dataset_id();
    // an allowance too small for the view is incomplete, not unavailable
    let mut r = Resolver::new(Control::none(), 2048).unwrap();
    assert_eq!(
        code(r.stored_fact("r", &s, Some(&all()), &fact(&s, main, 1, Some(G), ab()))),
        "incomplete-evidence"
    );
    // cancellation keeps the request error contract
    let flag = Arc::new(AtomicBool::new(false));
    let control = Control::with_cancel(flag.clone());
    let mut r = Resolver::new(control, MEMORY_BYTES).unwrap();
    flag.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(
        r.stored_fact("r", &s, Some(&all()), &fact(&s, main, 1, Some(G), ab())),
        Err(Error::Cancelled)
    ));
    // views of one commit are prepared once and reused
    let mut r = resolver();
    r.stored_fact("a", &s, Some(&all()), &fact(&s, main, 1, Some(G), ab()))
        .unwrap();
    let used = r.preparation().inner_used();
    r.stored_fact("b", &s, Some(&all()), &fact(&s, main, 1, Some(G), ab()))
        .unwrap();
    assert_eq!(r.preparation().inner_used(), used);
}

use crate::access::{Decider, Exemptions, GuardDecision};

/// A guard decision that exempts the listed graphs through the controlled contract.
struct Exempt(&'static [&'static str]);

impl GuardDecision for Exempt {
    fn exempt(&self, _: &Arc<Snapshot>) -> Vec<String> {
        unreachable!("only the controlled contract is used")
    }
    fn exempt_controlled(
        &self,
        _: &crate::access::GuardSnapshot<'_>,
        preparation: &Preparation,
    ) -> Result<Exemptions> {
        let mut out = Exemptions::new(preparation)?;
        for g in self.0 {
            out.push(g)?;
        }
        Ok(out)
    }
}

/// A guard decided at the snapshot exempts its graph through the controlled provider
/// contract, so a reference into an exempt guarded graph verifies.
#[test]
fn a_guarded_graph_is_decided_at_the_snapshot() {
    let (_dir, s) = setup();
    let main = s.dataset_id();
    let guarded = |exempt: &'static [&'static str]| {
        Arc::new(GraphAccess::graphs(
            Graphs::All.guarded_by("urn:*", Decider(Arc::new(Exempt(exempt)))),
            Graphs::none(),
        ))
    };
    let mut r = resolver();
    r.stored_fact(
        "r",
        &s,
        Some(&guarded(&[G])),
        &fact(&s, main, 1, Some(G), ab()),
    )
    .unwrap();
    let mut r = resolver();
    assert_eq!(
        code(r.stored_fact(
            "r",
            &s,
            Some(&guarded(&[])),
            &fact(&s, main, 1, Some(G), ab())
        )),
        "evidence-unavailable"
    );
}

/// Branch identity lookups wait for the branch table under the request's controls.
#[test]
fn branch_lookups_observe_the_deadline_while_the_table_is_held() {
    let (_dir, s) = setup();
    let dev = s.create_branch("dev", &BranchOptions::default()).unwrap();
    let held = s.hold_branch_table_for_test();
    let soon = || Some(std::time::Instant::now() + std::time::Duration::from_millis(50));
    let started = std::time::Instant::now();
    let options = crate::guard::WriteOptions {
        deadline: soon(),
        ..Default::default()
    };
    assert!(matches!(
        s.listed_branch_name(dev.id, &options),
        Err(Error::Timeout)
    ));
    let control = Control {
        deadline: soon(),
        ..Control::none()
    };
    let mut r = Resolver::new(control.clone(), MEMORY_BYTES).unwrap();
    assert!(matches!(
        r.stored_fact("r", &s, Some(&all()), &fact(&s, dev.id, 1, Some(G), ab())),
        Err(Error::Timeout)
    ));
    let preparation = Preparation::new(
        Control {
            deadline: soon(),
            ..Control::none()
        },
        MEMORY_BYTES,
    )
    .unwrap();
    assert!(matches!(
        s.branch_known_prepared(dev.id, &preparation),
        Err(Error::Timeout)
    ));
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    drop(held);
    assert_eq!(
        s.listed_branch_name(dev.id, &Default::default()).unwrap(),
        Some("dev".to_string())
    );
    assert!(
        s.branch_known_prepared(dev.id, &Preparation::new(Control::none(), 4096).unwrap())
            .unwrap()
    );
}

/// An anchor is decided from the reference alone.
#[test]
fn anchors_are_checked_before_any_lookup() {
    let s = Store::in_memory(StoreOptions::default());
    let mut f = fact(
        &s,
        s.dataset_id(),
        0,
        None,
        Triple::new(BlankNode::new("x").unwrap(), iri("urn:p"), iri("urn:o")),
    );
    assert_eq!(code(check_anchor("r", &f)), "unanchored-evidence");
    f.anchor = Some(BlankAnchor::Reifier(iri("urn:r")));
    assert!(check_anchor("r", &f).unwrap());
    f.expected = ab();
    assert!(!check_anchor("r", &f).unwrap());
}

/// A graph the grants refuse whatever a guard decides is refused before the history is
/// read, so an existing commit and a missing one answer alike even when preparing the
/// existing commit's view would exceed the allowance.
#[test]
fn static_graph_denials_hold_under_an_undecided_guard() {
    let (_dir, s) = setup();
    let main = s.dataset_id();
    let guarded = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["urn:other", "urn:guarded:*"], &[]))
            .guarded_by("urn:guarded:*", Decider(Arc::new(Exempt(&[])))),
        Graphs::none(),
    ));
    assert!(guarded.read.undecided());
    let answer = |commit: u64| {
        let mut r = Resolver::new(Control::none(), 2048).unwrap();
        message(r.stored_fact(
            "r",
            &s,
            Some(&guarded),
            &fact(&s, main, commit, Some(G), ab()),
        ))
    };
    assert_eq!(answer(1), "evidence reference `r` is unavailable");
    assert_eq!(answer(1), answer(99));
    // the same allowance with a readable graph reaches the view and is incomplete
    let mut r = Resolver::new(Control::none(), 2048).unwrap();
    assert_eq!(
        code(r.stored_fact(
            "r",
            &s,
            Some(&guarded),
            &fact(&s, main, 1, Some("urn:other"), ab())
        )),
        "incomplete-evidence"
    );
}

/// Helper: configure an in-memory store with evidence source/proposal graphs and insert
/// authenticated records signed with the current graph protection nonce.
fn configured_evidence_store() -> (Store, Uuid) {
    let s = Store::in_memory(StoreOptions::default());
    let settings = super::super::Settings {
        enabled: true,
        source_records: vec!["urn:ev:sources".into()],
        proposals: vec!["urn:ev:claims".into()],
        ..Default::default()
    };
    let canonical = settings.canonical(&Control::none()).unwrap();
    let entry = crate::managed::OwnerEntry::for_settings(
        settings.profile,
        settings.managed_graphs(),
        canonical.bytes(),
    );
    let graphs = s
        .enable_managed_at(OwnerKind::Evidence, entry, canonical.bytes(), 0)
        .unwrap();
    let nonce = graphs.owners[&OwnerKind::Evidence].protections["urn:ev:sources"];
    (s, nonce)
}

fn insert_managed_quads(s: &Store, quads: Vec<oxrdf::Quad>) {
    let cap = s
        .managed_writer(OwnerKind::Evidence, Uuid::new_v4())
        .unwrap();
    let mut txn = s
        .try_write_with(crate::commit::CommitKind::Transaction, Default::default())
        .unwrap();
    txn.set_managed(cap).unwrap();
    let mut labels = std::collections::HashMap::new();
    for q in &quads {
        let ids = txn.encode_quad(q, &mut labels).unwrap();
        txn.insert(ids).unwrap();
    }
    txn.commit().unwrap();
}

#[test]
fn existing_record_verifiers_enforce_memory_cancellation_and_triple_masks() {
    let (s, nonce) = configured_evidence_store();
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let op = iri("urn:op:1");
    let rev = iri("urn:rev:1");
    let rend = iri("urn:rend:1");
    let pass = iri("urn:pass:1");
    let json_bytes = format!(r#"{{"payload":"{}"}}"#, "x".repeat(4096));
    let json_digest = Sha256Digest::of_bytes(json_bytes.as_bytes(), &Control::none()).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(json_bytes.as_bytes());
    let rend_text = "alpha café beta".repeat(256);
    let selected: String = rend_text.chars().skip(6).take(4).collect();
    assert_eq!(selected, "café");
    let span_digest = Sha256Digest::of_bytes(selected.as_bytes(), &Control::none()).unwrap();
    let q =
        |sub: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(sub.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));
    let sel = iri("urn:pass:1#selector");
    insert_managed_quads(
        &s,
        vec![
            q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
            q(
                &op,
                &format!("{EV}datasetId"),
                lit(&s.dataset_id().to_string()),
            ),
            q(
                &op,
                &format!("{EV}branchId"),
                lit(&s.branch_id().to_string()),
            ),
            q(&op, &format!("{EV}commit"), int_lit(1)),
            q(
                &op,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            // SourceRevision with retained JSON bytes
            q(
                &rev,
                RDF_TYPE,
                iri(kind_iri(RecordKind::SourceRevision)).into(),
            ),
            q(&rev, &format!("{EV}availabilityReceipt"), op.clone().into()),
            q(
                &rev,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &rev,
                &format!("{EV}contentDigest"),
                lit(&json_digest.to_string()),
            ),
            q(
                &rev,
                &format!("{EV}retainedBytes"),
                Term::Literal(Literal::new_typed_literal(b64, iri(XSD_BASE64_BINARY))),
            ),
            // Rendition with normalizedText
            q(&rend, RDF_TYPE, iri(kind_iri(RecordKind::Rendition)).into()),
            q(
                &rend,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rend,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&rend, PROV_WAS_DERIVED_FROM, rev.clone().into()),
            q(&rend, &format!("{EV}normalizedText"), lit(&rend_text)),
            // Passage referencing rend and rev
            q(&pass, RDF_TYPE, iri(kind_iri(RecordKind::Passage)).into()),
            q(
                &pass,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &pass,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&pass, &format!("{EV}sourceRevision"), rev.clone().into()),
            q(&pass, &format!("{OA}hasSource"), rend.clone().into()),
            q(&pass, &format!("{OA}hasSelector"), sel.clone().into()),
            q(&sel, &format!("{OA}start"), int_lit(6)),
            q(&sel, &format!("{OA}end"), int_lit(10)),
            q(
                &pass,
                &format!("{EV}textDigest"),
                lit(&span_digest.to_string()),
            ),
        ],
    );

    let val_digest = Sha256Digest::of_bytes(
        format!(r#""{}""#, "x".repeat(4096)).as_bytes(),
        &Control::none(),
    )
    .unwrap();

    // Baseline verification succeeds in both Delta and compacted Vocab states.
    for compacted in [false, true] {
        if compacted {
            s.compact().unwrap();
        }
        let mut r = resolver();
        r.verify_proposed_passages(
            &s,
            &s,
            Some(&all()),
            &rend,
            &[ProposedPassage {
                key: "p1",
                revision: &rev,
                start: 6,
                end: 10,
                text_digest: span_digest,
                quote: Some("café"),
            }],
        )
        .unwrap();
        r.verify_passage_reference("ref1", &s, &s, Some(&all()), &pass, &rev, &rend)
            .unwrap();
        r.verify_structured_references(
            &s,
            &s,
            Some(&all()),
            &rev,
            &[ProposedStructured {
                key: "s1",
                pointer: "/payload",
                value_digest: val_digest,
            }],
        )
        .unwrap();
    }

    // Tight memory allowance refuses with incomplete-evidence (not unavailable).
    let mut tight = Resolver::new(Control::none(), 16 * 1024).unwrap();
    assert_eq!(
        code(tight.verify_structured_references(
            &s,
            &s,
            Some(&all()),
            &rev,
            &[ProposedStructured {
                key: "s1",
                pointer: "/payload",
                value_digest: val_digest,
            }],
        )),
        "incomplete-evidence"
    );
    let mut tight_p = Resolver::new(Control::none(), 12 * 1024).unwrap();
    assert_eq!(
        code(tight_p.verify_proposed_passages(
            &s,
            &s,
            Some(&all()),
            &rend,
            &[ProposedPassage {
                key: "p1",
                revision: &rev,
                start: 6,
                end: 10,
                text_digest: span_digest,
                quote: Some("café"),
            }],
        )),
        "incomplete-evidence"
    );

    // Cancellation propagates Error::Cancelled.
    let flag = Arc::new(AtomicBool::new(false));
    let mut cancelled = Resolver::new(Control::with_cancel(flag.clone()), MEMORY_BYTES).unwrap();
    flag.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(matches!(
        cancelled.verify_structured_references(
            &s,
            &s,
            Some(&all()),
            &rev,
            &[ProposedStructured {
                key: "s1",
                pointer: "/payload",
                value_digest: val_digest,
            }],
        ),
        Err(Error::Cancelled)
    ));

    // Triple-level protections hiding retainedBytes, normalizedText, or sourceRevision
    // answer identically with evidence-unavailable.
    let hide_pred = |pred: &str| {
        let protection = Protection {
            name: "hidden".into(),
            predicates: Some(vec![pred.to_string()]),
            classes: None,
            subclasses: false,
            graphs: None,
            pattern: None,
            prefixes: Default::default(),
            hide_inferences: false,
        };
        let rules = TripleRules {
            rules: vec![Rule {
                protection: Arc::new(protection),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Default::default(),
            limits: Default::default(),
        };
        Arc::new(GraphAccess::with_triples(Graphs::All, Graphs::All, rules))
    };
    let mut r = resolver();
    assert_eq!(
        code(r.verify_structured_references(
            &s,
            &s,
            Some(&hide_pred(&format!("{EV}retainedBytes"))),
            &rev,
            &[ProposedStructured {
                key: "s1",
                pointer: "/payload",
                value_digest: val_digest,
            }],
        )),
        "evidence-unavailable"
    );
    assert_eq!(
        code(r.verify_proposed_passages(
            &s,
            &s,
            Some(&hide_pred(&format!("{EV}normalizedText"))),
            &rend,
            &[ProposedPassage {
                key: "p1",
                revision: &rev,
                start: 6,
                end: 10,
                text_digest: span_digest,
                quote: Some("café"),
            }],
        )),
        "evidence-unavailable"
    );
    assert_eq!(
        code(r.verify_proposed_passages(
            &s,
            &s,
            Some(&hide_pred(PROV_WAS_DERIVED_FROM)),
            &rend,
            &[ProposedPassage {
                key: "p1",
                revision: &rev,
                start: 6,
                end: 10,
                text_digest: span_digest,
                quote: Some("café"),
            }],
        )),
        "evidence-unavailable"
    );
    assert_eq!(
        code(r.verify_passage_reference(
            "ref1",
            &s,
            &s,
            Some(&hide_pred(&format!("{EV}sourceRevision"))),
            &pass,
            &rev,
            &rend,
        )),
        "evidence-unavailable"
    );
    assert_eq!(
        code(r.verify_structured_references(
            &s,
            &s,
            Some(&hide_pred(&format!("{EV}contentDigest"))),
            &rev,
            &[ProposedStructured {
                key: "s1",
                pointer: "/payload",
                value_digest: val_digest,
            }],
        )),
        "evidence-unavailable"
    );
}

#[test]
fn masked_missing_and_metadata_only_selections_have_full_body_parity() {
    let (s, nonce) = configured_evidence_store();
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let op = iri("urn:op:parity");
    let rev1 = iri("urn:rev:1");
    let rev2 = iri("urn:rev:2");
    let rev_meta = iri("urn:rev:meta");
    let rend1 = iri("urn:rend:1");
    let rend2 = iri("urn:rend:2");
    let rend_meta = iri("urn:rend:meta");
    let pass1 = iri("urn:pass:1");
    let sel1 = iri("urn:pass:1#sel");
    let missing_iri = iri("urn:missing:target");

    let json_bytes = r#"{"k":"v"}"#;
    let json_digest = Sha256Digest::of_bytes(json_bytes.as_bytes(), &Control::none()).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(json_bytes.as_bytes());
    let val_digest = Sha256Digest::of_bytes(b"\"v\"", &Control::none()).unwrap();
    let text = "hello world";
    let span_digest = Sha256Digest::of_bytes(b"world", &Control::none()).unwrap();

    let q =
        |sub: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(sub.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));
    let auth = |sub: &NamedNode, kind: RecordKind| {
        vec![
            q(sub, RDF_TYPE, iri(kind_iri(kind)).into()),
            q(sub, &format!("{EV}availabilityReceipt"), op.clone().into()),
            q(
                sub,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
        ]
    };

    let mut quads = vec![
        q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
        q(
            &op,
            &format!("{EV}datasetId"),
            lit(&s.dataset_id().to_string()),
        ),
        q(
            &op,
            &format!("{EV}branchId"),
            lit(&s.branch_id().to_string()),
        ),
        q(&op, &format!("{EV}commit"), int_lit(1)),
        q(
            &op,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
    ];
    quads.extend(auth(&rev1, RecordKind::SourceRevision));
    quads.push(q(
        &rev1,
        &format!("{EV}contentDigest"),
        lit(&json_digest.to_string()),
    ));
    quads.push(q(
        &rev1,
        &format!("{EV}retainedBytes"),
        Term::Literal(Literal::new_typed_literal(b64, iri(XSD_BASE64_BINARY))),
    ));
    quads.extend(auth(&rev2, RecordKind::SourceRevision));
    quads.extend(auth(&rev_meta, RecordKind::SourceRevision));
    quads.push(q(
        &rev_meta,
        &format!("{EV}contentDigest"),
        lit(&json_digest.to_string()),
    ));

    quads.extend(auth(&rend1, RecordKind::Rendition));
    quads.push(q(&rend1, PROV_WAS_DERIVED_FROM, rev1.clone().into()));
    quads.push(q(&rend1, &format!("{EV}normalizedText"), lit(text)));

    quads.extend(auth(&rend2, RecordKind::Rendition));
    quads.push(q(&rend2, PROV_WAS_DERIVED_FROM, rev2.clone().into()));
    quads.push(q(&rend2, &format!("{EV}normalizedText"), lit(text)));

    quads.extend(auth(&rend_meta, RecordKind::Rendition));
    quads.push(q(&rend_meta, PROV_WAS_DERIVED_FROM, rev1.clone().into()));

    quads.extend(auth(&pass1, RecordKind::Passage));
    quads.push(q(
        &pass1,
        &format!("{EV}sourceRevision"),
        rev1.clone().into(),
    ));
    quads.push(q(&pass1, &format!("{OA}hasSource"), rend1.clone().into()));
    quads.push(q(&pass1, &format!("{OA}hasSelector"), sel1.clone().into()));
    quads.push(q(&sel1, &format!("{OA}start"), int_lit(6)));
    quads.push(q(&sel1, &format!("{OA}end"), int_lit(11)));
    quads.push(q(
        &pass1,
        &format!("{EV}textDigest"),
        lit(&span_digest.to_string()),
    ));
    insert_managed_quads(&s, quads);

    let hide_pred = |pred: &str| {
        let protection = Protection {
            name: "hidden".into(),
            predicates: Some(vec![pred.to_string()]),
            classes: None,
            subclasses: false,
            graphs: None,
            pattern: None,
            prefixes: Default::default(),
            hide_inferences: false,
        };
        let rules = TripleRules {
            rules: vec![Rule {
                protection: Arc::new(protection),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Default::default(),
            limits: Default::default(),
        };
        Arc::new(GraphAccess::with_triples(Graphs::All, Graphs::All, rules))
    };

    // 1. Proposed passage of existing rendition: absent vs metadata-only vs masked
    //    ev:normalizedText / prov:wasDerivedFrom — both matching and MISMATCHED revisions.
    let prop_err = |target: &NamedNode, rev: &NamedNode, access: Arc<GraphAccess>| {
        let mut r = resolver();
        let e = r
            .verify_proposed_passages(
                &s,
                &s,
                Some(&access),
                target,
                &[ProposedPassage {
                    key: "p1",
                    revision: rev,
                    start: 6,
                    end: 11,
                    text_digest: span_digest,
                    quote: Some("world"),
                }],
            )
            .unwrap_err();
        (
            e.code().to_string(),
            e.to_string().replace(target.as_str(), "TARGET"),
        )
    };
    let absent_rend = prop_err(&missing_iri, &rev2, all());
    assert_eq!(absent_rend.0, "evidence-unavailable");
    assert_eq!(absent_rend.1, "evidence reference `TARGET` is unavailable");
    for rev in [&rev1, &rev2] {
        assert_eq!(prop_err(&rend_meta, rev, all()), absent_rend);
        assert_eq!(
            prop_err(&rend1, rev, hide_pred(&format!("{EV}normalizedText"))),
            absent_rend
        );
        assert_eq!(
            prop_err(&rend1, rev, hide_pred(PROV_WAS_DERIVED_FROM)),
            absent_rend
        );
    }

    // 2. Reference to existing passage: absent vs every required link/selector masked —
    //    both with matching and MISMATCHED revision/rendition.
    let pass_ref_err = |target: &NamedNode,
                        exp_rev: &NamedNode,
                        exp_rend: &NamedNode,
                        access: Arc<GraphAccess>| {
        let mut r = resolver();
        let e = r
            .verify_passage_reference("ref1", &s, &s, Some(&access), target, exp_rev, exp_rend)
            .unwrap_err();
        (
            e.code().to_string(),
            e.to_string().replace(target.as_str(), "TARGET"),
        )
    };
    let absent_pass = pass_ref_err(&missing_iri, &rev2, &rend2, all());
    assert_eq!(absent_pass.0, "evidence-unavailable");
    assert_eq!(absent_pass.1, "evidence reference `TARGET` is unavailable");
    for (exp_rev, exp_rend) in [(&rev1, &rend1), (&rev2, &rend1), (&rev1, &rend2)] {
        for pred in [
            format!("{OA}hasSource"),
            format!("{OA}hasSelector"),
            format!("{OA}start"),
            format!("{OA}end"),
            format!("{EV}textDigest"),
            format!("{EV}sourceRevision"),
            format!("{EV}normalizedText"),
            PROV_WAS_DERIVED_FROM.to_string(),
        ] {
            assert_eq!(
                pass_ref_err(&pass1, exp_rev, exp_rend, hide_pred(&pred)),
                absent_pass,
                "masking {pred} must match absent passage"
            );
        }
    }

    // 3. Structured reference: absent vs metadata-only vs masked retainedBytes/contentDigest.
    let struct_err = |target: &NamedNode, access: Arc<GraphAccess>| {
        let mut r = resolver();
        let e = r
            .verify_structured_references(
                &s,
                &s,
                Some(&access),
                target,
                &[ProposedStructured {
                    key: "s1",
                    pointer: "/k",
                    value_digest: val_digest,
                }],
            )
            .unwrap_err();
        (
            e.code().to_string(),
            e.to_string().replace(target.as_str(), "TARGET"),
        )
    };
    let absent_rev = struct_err(&missing_iri, all());
    assert_eq!(absent_rev.0, "evidence-unavailable");
    assert_eq!(absent_rev.1, "evidence reference `TARGET` is unavailable");
    assert_eq!(struct_err(&rev_meta, all()), absent_rev);
    assert_eq!(
        struct_err(&rev1, hide_pred(&format!("{EV}retainedBytes"))),
        absent_rev
    );
    assert_eq!(
        struct_err(&rev1, hide_pred(&format!("{EV}contentDigest"))),
        absent_rev
    );
}

#[test]
fn structured_content_digest_pointer_validation_and_ambiguous_conflicts() {
    let (s, nonce) = configured_evidence_store();
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let op = iri("urn:op:conflicts");
    let q =
        |sub: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(sub.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));
    let auth = |sub: &NamedNode, kind: RecordKind| {
        vec![
            q(sub, RDF_TYPE, iri(kind_iri(kind)).into()),
            q(sub, &format!("{EV}availabilityReceipt"), op.clone().into()),
            q(
                sub,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
        ]
    };

    let json = r#"{"a":1}"#;
    let good_digest = Sha256Digest::of_bytes(json.as_bytes(), &Control::none()).unwrap();
    let wrong_digest = Sha256Digest::of_bytes(b"different", &Control::none()).unwrap();
    let val_digest = Sha256Digest::of_bytes(b"1", &Control::none()).unwrap();
    let b64 = base64::engine::general_purpose::STANDARD.encode(json.as_bytes());
    let text = "hello";
    let text_digest = Sha256Digest::of_bytes(b"he", &Control::none()).unwrap();

    let rev_ok = iri("urn:rev:ok");
    let rev_no_digest = iri("urn:rev:no-digest");
    let rev_wrong_digest = iri("urn:rev:wrong-digest");
    let rev_bad_b64 = iri("urn:rev:bad-b64");
    let rev_multi_bytes = iri("urn:rev:multi-bytes");
    let rend_multi_rev = iri("urn:rend:multi-rev");
    let rend_multi_text = iri("urn:rend:multi-text");
    let rend_ok = iri("urn:rend:ok");
    let pass_multi_rev = iri("urn:pass:multi-rev");
    let pass_multi_src = iri("urn:pass:multi-src");
    let sel_mr = iri("urn:pass:multi-rev#sel");
    let sel_ms = iri("urn:pass:multi-src#sel");

    let mut quads = vec![
        q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
        q(
            &op,
            &format!("{EV}datasetId"),
            lit(&s.dataset_id().to_string()),
        ),
        q(
            &op,
            &format!("{EV}branchId"),
            lit(&s.branch_id().to_string()),
        ),
        q(&op, &format!("{EV}commit"), int_lit(1)),
        q(
            &op,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
    ];
    // rev_ok: valid JSON revision
    quads.extend(auth(&rev_ok, RecordKind::SourceRevision));
    quads.push(q(
        &rev_ok,
        &format!("{EV}contentDigest"),
        lit(&good_digest.to_string()),
    ));
    quads.push(q(
        &rev_ok,
        &format!("{EV}retainedBytes"),
        Term::Literal(Literal::new_typed_literal(&b64, iri(XSD_BASE64_BINARY))),
    ));
    // rev_no_digest: retainedBytes without ev:contentDigest
    quads.extend(auth(&rev_no_digest, RecordKind::SourceRevision));
    quads.push(q(
        &rev_no_digest,
        &format!("{EV}retainedBytes"),
        Term::Literal(Literal::new_typed_literal(&b64, iri(XSD_BASE64_BINARY))),
    ));
    // rev_wrong_digest: present ev:contentDigest disagrees with retainedBytes
    quads.extend(auth(&rev_wrong_digest, RecordKind::SourceRevision));
    quads.push(q(
        &rev_wrong_digest,
        &format!("{EV}contentDigest"),
        lit(&wrong_digest.to_string()),
    ));
    quads.push(q(
        &rev_wrong_digest,
        &format!("{EV}retainedBytes"),
        Term::Literal(Literal::new_typed_literal(&b64, iri(XSD_BASE64_BINARY))),
    ));
    // rev_bad_b64: corrupted base64
    quads.extend(auth(&rev_bad_b64, RecordKind::SourceRevision));
    quads.push(q(
        &rev_bad_b64,
        &format!("{EV}contentDigest"),
        lit(&good_digest.to_string()),
    ));
    quads.push(q(
        &rev_bad_b64,
        &format!("{EV}retainedBytes"),
        Term::Literal(Literal::new_typed_literal(
            "!!!not-base64!!!",
            iri(XSD_BASE64_BINARY),
        )),
    ));
    // rev_multi_bytes: multiple ev:retainedBytes
    quads.extend(auth(&rev_multi_bytes, RecordKind::SourceRevision));
    quads.push(q(
        &rev_multi_bytes,
        &format!("{EV}contentDigest"),
        lit(&good_digest.to_string()),
    ));
    quads.push(q(
        &rev_multi_bytes,
        &format!("{EV}retainedBytes"),
        Term::Literal(Literal::new_typed_literal(&b64, iri(XSD_BASE64_BINARY))),
    ));
    quads.push(q(
        &rev_multi_bytes,
        &format!("{EV}retainedBytes"),
        Term::Literal(Literal::new_typed_literal("e30=", iri(XSD_BASE64_BINARY))),
    ));
    // rend_ok
    quads.extend(auth(&rend_ok, RecordKind::Rendition));
    quads.push(q(&rend_ok, PROV_WAS_DERIVED_FROM, rev_ok.clone().into()));
    quads.push(q(&rend_ok, &format!("{EV}normalizedText"), lit(text)));
    // rend_multi_rev: multiple prov:wasDerivedFrom
    quads.extend(auth(&rend_multi_rev, RecordKind::Rendition));
    quads.push(q(
        &rend_multi_rev,
        PROV_WAS_DERIVED_FROM,
        rev_ok.clone().into(),
    ));
    quads.push(q(
        &rend_multi_rev,
        PROV_WAS_DERIVED_FROM,
        rev_no_digest.clone().into(),
    ));
    quads.push(q(
        &rend_multi_rev,
        &format!("{EV}normalizedText"),
        lit(text),
    ));
    // rend_multi_text: multiple ev:normalizedText
    quads.extend(auth(&rend_multi_text, RecordKind::Rendition));
    quads.push(q(
        &rend_multi_text,
        PROV_WAS_DERIVED_FROM,
        rev_ok.clone().into(),
    ));
    quads.push(q(
        &rend_multi_text,
        &format!("{EV}normalizedText"),
        lit(text),
    ));
    quads.push(q(
        &rend_multi_text,
        &format!("{EV}normalizedText"),
        lit("other"),
    ));
    // pass_multi_rev: multiple ev:sourceRevision
    quads.extend(auth(&pass_multi_rev, RecordKind::Passage));
    quads.push(q(
        &pass_multi_rev,
        &format!("{EV}sourceRevision"),
        rev_ok.clone().into(),
    ));
    quads.push(q(
        &pass_multi_rev,
        &format!("{EV}sourceRevision"),
        rev_no_digest.clone().into(),
    ));
    quads.push(q(
        &pass_multi_rev,
        &format!("{OA}hasSource"),
        rend_ok.clone().into(),
    ));
    quads.push(q(
        &pass_multi_rev,
        &format!("{OA}hasSelector"),
        sel_mr.clone().into(),
    ));
    quads.push(q(&sel_mr, &format!("{OA}start"), int_lit(0)));
    quads.push(q(&sel_mr, &format!("{OA}end"), int_lit(2)));
    quads.push(q(
        &pass_multi_rev,
        &format!("{EV}textDigest"),
        lit(&text_digest.to_string()),
    ));
    // pass_multi_src: multiple oa:hasSource
    quads.extend(auth(&pass_multi_src, RecordKind::Passage));
    quads.push(q(
        &pass_multi_src,
        &format!("{EV}sourceRevision"),
        rev_ok.clone().into(),
    ));
    quads.push(q(
        &pass_multi_src,
        &format!("{OA}hasSource"),
        rend_ok.clone().into(),
    ));
    quads.push(q(
        &pass_multi_src,
        &format!("{OA}hasSource"),
        rend_multi_rev.clone().into(),
    ));
    quads.push(q(
        &pass_multi_src,
        &format!("{OA}hasSelector"),
        sel_ms.clone().into(),
    ));
    quads.push(q(&sel_ms, &format!("{OA}start"), int_lit(0)));
    quads.push(q(&sel_ms, &format!("{OA}end"), int_lit(2)));
    quads.push(q(
        &pass_multi_src,
        &format!("{EV}textDigest"),
        lit(&text_digest.to_string()),
    ));
    insert_managed_quads(&s, quads);

    let mut r = resolver();
    // Missing ev:contentDigest -> evidence-unavailable.
    assert_eq!(
        code(r.verify_structured_references(
            &s,
            &s,
            Some(&all()),
            &rev_no_digest,
            &[ProposedStructured {
                key: "s1",
                pointer: "/a",
                value_digest: val_digest,
            }],
        )),
        "evidence-unavailable"
    );
    // Mismatched ev:contentDigest -> span-mismatch (per C25).
    assert_eq!(
        code(r.verify_structured_references(
            &s,
            &s,
            Some(&all()),
            &rev_wrong_digest,
            &[ProposedStructured {
                key: "s1",
                pointer: "/a",
                value_digest: val_digest,
            }],
        )),
        "span-mismatch"
    );
    // Corrupted base64 -> immutable-record-conflict.
    assert_eq!(
        code(r.verify_structured_references(
            &s,
            &s,
            Some(&all()),
            &rev_bad_b64,
            &[ProposedStructured {
                key: "s1",
                pointer: "/a",
                value_digest: val_digest,
            }],
        )),
        "immutable-record-conflict"
    );
    // Malformed RFC 6901 pointers in direct Rust API -> Error::Invalid (not span-mismatch).
    for bad_ptr in ["/bad~2", "/bad~", "no-leading-slash"] {
        let err = r
            .verify_structured_references(
                &s,
                &s,
                Some(&all()),
                &rev_ok,
                &[ProposedStructured {
                    key: "s1",
                    pointer: bad_ptr,
                    value_digest: val_digest,
                }],
            )
            .unwrap_err();
        assert!(
            matches!(err, Error::Invalid(_)),
            "pointer {bad_ptr:?} should return Error::Invalid, got {err:?}"
        );
    }
    // Multi-valued predicates -> immutable-record-conflict.
    assert_eq!(
        code(r.verify_structured_references(
            &s,
            &s,
            Some(&all()),
            &rev_multi_bytes,
            &[ProposedStructured {
                key: "s1",
                pointer: "/a",
                value_digest: val_digest,
            }],
        )),
        "immutable-record-conflict"
    );
    assert_eq!(
        code(r.verify_proposed_passages(
            &s,
            &s,
            Some(&all()),
            &rend_multi_rev,
            &[ProposedPassage {
                key: "p1",
                revision: &rev_ok,
                start: 0,
                end: 2,
                text_digest,
                quote: Some("he"),
            }],
        )),
        "immutable-record-conflict"
    );
    assert_eq!(
        code(r.verify_proposed_passages(
            &s,
            &s,
            Some(&all()),
            &rend_multi_text,
            &[ProposedPassage {
                key: "p1",
                revision: &rev_ok,
                start: 0,
                end: 2,
                text_digest,
                quote: Some("he"),
            }],
        )),
        "immutable-record-conflict"
    );
    assert_eq!(
        code(r.verify_passage_reference(
            "ref1",
            &s,
            &s,
            Some(&all()),
            &pass_multi_rev,
            &rev_ok,
            &rend_ok,
        )),
        "immutable-record-conflict"
    );
    assert_eq!(
        code(r.verify_passage_reference(
            "ref2",
            &s,
            &s,
            Some(&all()),
            &pass_multi_src,
            &rev_ok,
            &rend_ok,
        )),
        "immutable-record-conflict"
    );
}

#[test]
fn compacted_large_json_revision_tight_grammar_scratch_and_midstream_cancel() {
    let (s, nonce) = configured_evidence_store();
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let op = iri("urn:op:large");
    let rev_large = iri("urn:rev:large");
    let q =
        |sub: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(sub.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));

    // 13 MiB JSON revision (~17.33 MiB base64) compacted into Vocab: previously
    // exceeded the 64 MiB allowance when with_typed_literal held ~3x base64 workspace
    // across JSON selection.
    let big_json = format!(
        r#"{{"tail":"ok","blob":"{}"}}"#,
        "a".repeat(13 * 1024 * 1024)
    );
    let big_digest = Sha256Digest::of_bytes(big_json.as_bytes(), &Control::none()).unwrap();
    let big_b64 = base64::engine::general_purpose::STANDARD.encode(big_json.as_bytes());
    let ok_digest = Sha256Digest::of_bytes(b"\"ok\"", &Control::none()).unwrap();

    insert_managed_quads(
        &s,
        vec![
            q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
            q(
                &op,
                &format!("{EV}datasetId"),
                lit(&s.dataset_id().to_string()),
            ),
            q(
                &op,
                &format!("{EV}branchId"),
                lit(&s.branch_id().to_string()),
            ),
            q(&op, &format!("{EV}commit"), int_lit(1)),
            q(
                &op,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &rev_large,
                RDF_TYPE,
                iri(kind_iri(RecordKind::SourceRevision)).into(),
            ),
            q(
                &rev_large,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rev_large,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &rev_large,
                &format!("{EV}contentDigest"),
                lit(&big_digest.to_string()),
            ),
            q(
                &rev_large,
                &format!("{EV}retainedBytes"),
                Term::Literal(Literal::new_typed_literal(big_b64, iri(XSD_BASE64_BINARY))),
            ),
        ],
    );
    s.compact().unwrap();

    // 13 MiB compacted JSON revision succeeds under the standard 64 MiB allowance.
    let mut r = resolver();
    r.verify_structured_references(
        &s,
        &s,
        Some(&all()),
        &rev_large,
        &[ProposedStructured {
            key: "big",
            pointer: "/tail",
            value_digest: ok_digest,
        }],
    )
    .unwrap();

    // Mid-stream cancellation during chunked base64 decoding propagates Error::Cancelled.
    let mut c = Resolver::new(Control::none(), MEMORY_BYTES).unwrap();
    CANCEL_BASE64_AT_CHUNK.with(|at| at.set(Some(2)));
    let cancelled = c.verify_structured_references(
        &s,
        &s,
        Some(&all()),
        &rev_large,
        &[ProposedStructured {
            key: "big",
            pointer: "/tail",
            value_digest: ok_digest,
        }],
    );
    CANCEL_BASE64_AT_CHUNK.with(|at| at.set(None));
    assert!(matches!(cancelled, Err(Error::Cancelled)));

    // Separate store for the shallow JSON grammar-scratch budget test so the 17 MiB
    // literal above cannot share a front-coded Vocab block with the shallow literal.
    let (s_shallow, nonce_shallow) = configured_evidence_store();
    let rev_shallow = iri("urn:rev:shallow");
    let shallow_json = r#"{"a":1}"#;
    let shallow_digest = Sha256Digest::of_bytes(shallow_json.as_bytes(), &Control::none()).unwrap();
    let shallow_b64 = base64::engine::general_purpose::STANDARD.encode(shallow_json.as_bytes());
    insert_managed_quads(
        &s_shallow,
        vec![
            q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
            q(
                &op,
                &format!("{EV}datasetId"),
                lit(&s_shallow.dataset_id().to_string()),
            ),
            q(
                &op,
                &format!("{EV}branchId"),
                lit(&s_shallow.branch_id().to_string()),
            ),
            q(&op, &format!("{EV}commit"), int_lit(1)),
            q(
                &op,
                &format!("{EV}graphProtection"),
                lit(&nonce_shallow.to_string()),
            ),
            q(
                &rev_shallow,
                RDF_TYPE,
                iri(kind_iri(RecordKind::SourceRevision)).into(),
            ),
            q(
                &rev_shallow,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rev_shallow,
                &format!("{EV}graphProtection"),
                lit(&nonce_shallow.to_string()),
            ),
            q(
                &rev_shallow,
                &format!("{EV}contentDigest"),
                lit(&shallow_digest.to_string()),
            ),
            q(
                &rev_shallow,
                &format!("{EV}retainedBytes"),
                Term::Literal(Literal::new_typed_literal(
                    shallow_b64,
                    iri(XSD_BASE64_BINARY),
                )),
            ),
        ],
    );
    s_shallow.compact().unwrap();

    // Tight preparation budget that admits record-graph decoding (~66 KiB peak),
    // record authentication (~10.4 KiB peak), vocabulary reconstruction, decoded bytes,
    // 256 root pointers (~86.2 KiB), and shallow traversal (< 0.5 KiB), then refuses
    // strictly at `VALIDATE_SCRATCH_BYTES` (4 KiB) grammar validation scratch.
    let mut probe = resolver();
    probe
        .record(
            "probe",
            &s_shallow,
            &s_shallow,
            Some(&all()),
            &RecordRequest {
                iri: rev_shallow.clone(),
                kinds: vec![RecordKind::SourceRevision],
                content_digest: None,
            },
        )
        .unwrap();
    let baseline = probe.preparation().inner_used();
    let shallow_refs: Vec<ProposedStructured<'_>> = (0..256)
        .map(|_| ProposedStructured {
            key: "shallow",
            pointer: "",
            value_digest: shallow_digest,
        })
        .collect();
    let tight_limit = baseline + 88_000;
    let mut tight = Resolver::new(Control::none(), tight_limit).unwrap();
    assert_eq!(
        code(tight.verify_structured_references(
            &s_shallow,
            &s_shallow,
            Some(&all()),
            &rev_shallow,
            &shallow_refs,
        )),
        "incomplete-evidence"
    );
    // Adding room for `VALIDATE_SCRATCH_BYTES` lets the shallow selection succeed.
    let mut enough = Resolver::new(Control::none(), tight_limit + 4096).unwrap();
    enough
        .verify_structured_references(
            &s_shallow,
            &s_shallow,
            Some(&all()),
            &rev_shallow,
            &shallow_refs,
        )
        .unwrap();
}

#[test]
fn repeated_passage_references_scan_rendition_text_once() {
    let (s, nonce) = configured_evidence_store();
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let op = iri("urn:op:scan");
    let rev = iri("urn:rev:scan");
    let rend = iri("urn:rend:scan");
    let pass = iri("urn:pass:scan");
    let sel = iri("urn:pass:scan#sel");
    let text = "abcdefgh".repeat(4096);
    let tail = &text[text.len() - 4..];
    let span_digest = Sha256Digest::of_bytes(tail.as_bytes(), &Control::none()).unwrap();
    let q =
        |sub: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(sub.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));
    insert_managed_quads(
        &s,
        vec![
            q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
            q(
                &op,
                &format!("{EV}datasetId"),
                lit(&s.dataset_id().to_string()),
            ),
            q(
                &op,
                &format!("{EV}branchId"),
                lit(&s.branch_id().to_string()),
            ),
            q(&op, &format!("{EV}commit"), int_lit(1)),
            q(
                &op,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &rev,
                RDF_TYPE,
                iri(kind_iri(RecordKind::SourceRevision)).into(),
            ),
            q(&rev, &format!("{EV}availabilityReceipt"), op.clone().into()),
            q(
                &rev,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&rend, RDF_TYPE, iri(kind_iri(RecordKind::Rendition)).into()),
            q(
                &rend,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rend,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&rend, PROV_WAS_DERIVED_FROM, rev.clone().into()),
            q(&rend, &format!("{EV}normalizedText"), lit(&text)),
            q(&pass, RDF_TYPE, iri(kind_iri(RecordKind::Passage)).into()),
            q(
                &pass,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &pass,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&pass, &format!("{EV}sourceRevision"), rev.clone().into()),
            q(&pass, &format!("{OA}hasSource"), rend.clone().into()),
            q(&pass, &format!("{OA}hasSelector"), sel.clone().into()),
            q(
                &sel,
                &format!("{OA}start"),
                int_lit((text.len() - 4) as u64),
            ),
            q(&sel, &format!("{OA}end"), int_lit(text.len() as u64)),
            q(
                &pass,
                &format!("{EV}textDigest"),
                lit(&span_digest.to_string()),
            ),
        ],
    );

    PASSAGE_TEXT_SCANS.with(|count| count.set(0));
    let mut r = resolver();
    for i in 0..5 {
        r.record(
            &format!("rec-{i}"),
            &s,
            &s,
            Some(&all()),
            &RecordRequest {
                iri: pass.clone(),
                kinds: vec![RecordKind::Passage],
                content_digest: None,
            },
        )
        .unwrap();
        r.verify_passage_reference(
            &format!("ref-{i}"),
            &s,
            &s,
            Some(&all()),
            &pass,
            &rev,
            &rend,
        )
        .unwrap();
    }
    assert_eq!(PASSAGE_TEXT_SCANS.with(std::cell::Cell::get), 1);

    // Re-protecting the graph invalidates the cached passage on the same Resolver.
    let settings = super::super::Settings {
        enabled: true,
        source_records: vec!["urn:ev:sources".into()],
        proposals: vec!["urn:ev:claims".into()],
        ..Default::default()
    };
    let canonical = settings.canonical(&Control::none()).unwrap();
    let entry = crate::managed::OwnerEntry::for_settings(
        settings.profile,
        settings.managed_graphs(),
        canonical.bytes(),
    );
    let reg_rev = s
        .detach_managed(OwnerKind::Evidence, "urn:ev:sources")
        .unwrap()
        .revision;
    s.enable_managed_at(OwnerKind::Evidence, entry, canonical.bytes(), reg_rev)
        .unwrap();
    assert_eq!(
        code(r.verify_passage_reference("ref-stale", &s, &s, Some(&all()), &pass, &rev, &rend)),
        "origin-not-reproduced"
    );
}

#[test]
fn direct_verify_passage_reference_refuses_duplicate_or_malformed_record_digests() {
    let (s, nonce) = configured_evidence_store();
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let op = iri("urn:op:digest-conflict");
    let rev = iri("urn:rev:dc");
    let rend = iri("urn:rend:dc");
    let pass_dup = iri("urn:pass:dc-dup");
    let sel_dup = iri("urn:pass:dc-dup#sel");
    let pass_bad = iri("urn:pass:dc-bad");
    let sel_bad = iri("urn:pass:dc-bad#sel");
    let text = "hello world";
    let span_digest = Sha256Digest::of_bytes(b"hello", &Control::none()).unwrap();
    let d1 = Sha256Digest::of_bytes(b"rec-1", &Control::none()).unwrap();
    let d2 = Sha256Digest::of_bytes(b"rec-2", &Control::none()).unwrap();
    let q =
        |sub: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(sub.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));

    insert_managed_quads(
        &s,
        vec![
            q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
            q(
                &op,
                &format!("{EV}datasetId"),
                lit(&s.dataset_id().to_string()),
            ),
            q(
                &op,
                &format!("{EV}branchId"),
                lit(&s.branch_id().to_string()),
            ),
            q(&op, &format!("{EV}commit"), int_lit(1)),
            q(
                &op,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&rend, RDF_TYPE, iri(kind_iri(RecordKind::Rendition)).into()),
            q(
                &rend,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rend,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&rend, PROV_WAS_DERIVED_FROM, rev.clone().into()),
            q(&rend, &format!("{EV}normalizedText"), lit(text)),
            // Passage 1: valid span and lineage, but two visible ev:recordDigest values.
            q(
                &pass_dup,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Passage)).into(),
            ),
            q(
                &pass_dup,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &pass_dup,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &pass_dup,
                &format!("{EV}sourceRevision"),
                rev.clone().into(),
            ),
            q(&pass_dup, &format!("{OA}hasSource"), rend.clone().into()),
            q(
                &pass_dup,
                &format!("{OA}hasSelector"),
                sel_dup.clone().into(),
            ),
            q(&sel_dup, &format!("{OA}start"), int_lit(0)),
            q(&sel_dup, &format!("{OA}end"), int_lit(5)),
            q(
                &pass_dup,
                &format!("{EV}textDigest"),
                lit(&span_digest.to_string()),
            ),
            q(
                &pass_dup,
                &format!("{EV}recordDigest"),
                lit(&d1.to_string()),
            ),
            q(
                &pass_dup,
                &format!("{EV}recordDigest"),
                lit(&d2.to_string()),
            ),
            // Passage 2: valid span and lineage, but malformed ev:contentDigest.
            q(
                &pass_bad,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Passage)).into(),
            ),
            q(
                &pass_bad,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &pass_bad,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &pass_bad,
                &format!("{EV}sourceRevision"),
                rev.clone().into(),
            ),
            q(&pass_bad, &format!("{OA}hasSource"), rend.clone().into()),
            q(
                &pass_bad,
                &format!("{OA}hasSelector"),
                sel_bad.clone().into(),
            ),
            q(&sel_bad, &format!("{OA}start"), int_lit(0)),
            q(&sel_bad, &format!("{OA}end"), int_lit(5)),
            q(
                &pass_bad,
                &format!("{EV}textDigest"),
                lit(&span_digest.to_string()),
            ),
            q(
                &pass_bad,
                &format!("{EV}contentDigest"),
                lit("not-a-digest"),
            ),
        ],
    );

    // Cold-cache direct calls must reject both passages with immutable-record-conflict.
    let mut r_dup = resolver();
    assert_eq!(
        code(r_dup.verify_passage_reference("dup", &s, &s, Some(&all()), &pass_dup, &rev, &rend,)),
        "immutable-record-conflict"
    );
    let mut r_bad = resolver();
    assert_eq!(
        code(r_bad.verify_passage_reference("bad", &s, &s, Some(&all()), &pass_bad, &rev, &rend,)),
        "immutable-record-conflict"
    );
}

#[test]
fn probe_plus_verify_reads_each_retained_literal_once_on_compacted_store() {
    let (s, nonce) = configured_evidence_store();
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let op = iri("urn:op:single-read");
    let rev_ok = iri("urn:rev:single-ok");
    let rev_meta = iri("urn:rev:single-meta");
    let rev_bad_shape = iri("urn:rev:single-bad-shape");
    let rend_ok = iri("urn:rend:single-ok");
    let rend_meta = iri("urn:rend:single-meta");
    let rend_bad_shape = iri("urn:rend:single-bad-shape");
    let json = r#"{"score":42}"#;
    let json_digest = Sha256Digest::of_bytes(json.as_bytes(), &Control::none()).unwrap();
    let val_digest = Sha256Digest::of_bytes(b"42", &Control::none()).unwrap();
    let json_b64 = base64::engine::general_purpose::STANDARD.encode(json.as_bytes());
    let text = "single vocabulary read check";
    let span_digest = Sha256Digest::of_bytes(b"single", &Control::none()).unwrap();

    let q =
        |sub: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(sub.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));

    insert_managed_quads(
        &s,
        vec![
            q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
            q(
                &op,
                &format!("{EV}datasetId"),
                lit(&s.dataset_id().to_string()),
            ),
            q(
                &op,
                &format!("{EV}branchId"),
                lit(&s.branch_id().to_string()),
            ),
            q(&op, &format!("{EV}commit"), int_lit(1)),
            q(
                &op,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            // Retained JSON SourceRevision
            q(
                &rev_ok,
                RDF_TYPE,
                iri(kind_iri(RecordKind::SourceRevision)).into(),
            ),
            q(
                &rev_ok,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rev_ok,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &rev_ok,
                &format!("{EV}contentDigest"),
                lit(&json_digest.to_string()),
            ),
            q(
                &rev_ok,
                &format!("{EV}retainedBytes"),
                Term::Literal(Literal::new_typed_literal(json_b64, iri(XSD_BASE64_BINARY))),
            ),
            // Metadata-only SourceRevision
            q(
                &rev_meta,
                RDF_TYPE,
                iri(kind_iri(RecordKind::SourceRevision)).into(),
            ),
            q(
                &rev_meta,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rev_meta,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &rev_meta,
                &format!("{EV}contentDigest"),
                lit(&json_digest.to_string()),
            ),
            // SourceRevision whose ev:retainedBytes is a Vocab IRI (wrong literal shape)
            q(
                &rev_bad_shape,
                RDF_TYPE,
                iri(kind_iri(RecordKind::SourceRevision)).into(),
            ),
            q(
                &rev_bad_shape,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rev_bad_shape,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &rev_bad_shape,
                &format!("{EV}contentDigest"),
                lit(&json_digest.to_string()),
            ),
            q(
                &rev_bad_shape,
                &format!("{EV}retainedBytes"),
                iri("urn:not:base64").into(),
            ),
            // Retained Rendition
            q(
                &rend_ok,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Rendition)).into(),
            ),
            q(
                &rend_ok,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rend_ok,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&rend_ok, PROV_WAS_DERIVED_FROM, rev_ok.clone().into()),
            q(&rend_ok, &format!("{EV}normalizedText"), lit(text)),
            // Metadata-only Rendition
            q(
                &rend_meta,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Rendition)).into(),
            ),
            q(
                &rend_meta,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rend_meta,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(&rend_meta, PROV_WAS_DERIVED_FROM, rev_ok.clone().into()),
            // Rendition whose ev:normalizedText is a Vocab IRI (wrong literal shape)
            q(
                &rend_bad_shape,
                RDF_TYPE,
                iri(kind_iri(RecordKind::Rendition)).into(),
            ),
            q(
                &rend_bad_shape,
                &format!("{EV}availabilityReceipt"),
                op.clone().into(),
            ),
            q(
                &rend_bad_shape,
                &format!("{EV}graphProtection"),
                lit(&nonce.to_string()),
            ),
            q(
                &rend_bad_shape,
                PROV_WAS_DERIVED_FROM,
                rev_ok.clone().into(),
            ),
            q(
                &rend_bad_shape,
                &format!("{EV}normalizedText"),
                iri("urn:not:simple-literal").into(),
            ),
        ],
    );
    s.compact().unwrap();

    // 1. Proposed passage on compacted rendition: Phase 1 probe does 0 literal reads,
    //    Phase 2 verify does 1 literal read -> 1 total read.
    let mut r = resolver();
    SIMPLE_LITERAL_READS.with(|c| c.set(0));
    let probe = r
        .probe_record_with_selection(
            rend_ok.as_str(),
            &s,
            &s,
            Some(&all()),
            &rend_ok,
            &[RecordKind::Rendition],
            SelectionRequirements {
                rendition_content: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(probe, SelectionProbe::DeferredLiteralShape);
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 0);
    r.verify_proposed_passages(
        &s,
        &s,
        Some(&all()),
        &rend_ok,
        &[ProposedPassage {
            key: "p0",
            revision: &rev_ok,
            start: 0,
            end: 6,
            text_digest: span_digest,
            quote: Some("single"),
        }],
    )
    .unwrap();
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 1);

    // 2. Structured reference on compacted revision: Phase 1 probe does 0 literal reads,
    //    Phase 2 verify does 1 literal read -> 1 total read.
    TYPED_LITERAL_READS.with(|c| c.set(0));
    let probe = r
        .probe_record_with_selection(
            rev_ok.as_str(),
            &s,
            &s,
            Some(&all()),
            &rev_ok,
            &[RecordKind::SourceRevision],
            SelectionRequirements {
                structured_content: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(probe, SelectionProbe::DeferredLiteralShape);
    assert_eq!(TYPED_LITERAL_READS.with(std::cell::Cell::get), 0);
    r.verify_structured_references(
        &s,
        &s,
        Some(&all()),
        &rev_ok,
        &[ProposedStructured {
            key: "s0",
            pointer: "/score",
            value_digest: val_digest,
        }],
    )
    .unwrap();
    assert_eq!(TYPED_LITERAL_READS.with(std::cell::Cell::get), 1);

    // 3. Metadata-only targets fail in Phase 1 with 0 literal reads.
    SIMPLE_LITERAL_READS.with(|c| c.set(0));
    TYPED_LITERAL_READS.with(|c| c.set(0));
    assert_eq!(
        code(r.probe_record_with_selection(
            rend_meta.as_str(),
            &s,
            &s,
            Some(&all()),
            &rend_meta,
            &[RecordKind::Rendition],
            SelectionRequirements {
                rendition_content: true,
                ..Default::default()
            },
        )),
        "evidence-unavailable"
    );
    assert_eq!(
        code(r.probe_record_with_selection(
            rev_meta.as_str(),
            &s,
            &s,
            Some(&all()),
            &rev_meta,
            &[RecordKind::SourceRevision],
            SelectionRequirements {
                structured_content: true,
                ..Default::default()
            },
        )),
        "evidence-unavailable"
    );
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 0);
    assert_eq!(TYPED_LITERAL_READS.with(std::cell::Cell::get), 0);

    // 4. Incompatible kind constraint on selected target: verifies literal shape once on
    //    a fresh resolver so wrong-shape targets answer `evidence-unavailable` while
    //    readable targets preserve `immutable-record-conflict`, and a subsequent fallback
    //    `verify_selection_literal_shape` reuses the cached outcome with 0 extra reads.
    let mut r_incompat = resolver();
    SIMPLE_LITERAL_READS.with(|c| c.set(0));
    assert_eq!(
        code(r_incompat.probe_record_with_selection(
            rend_ok.as_str(),
            &s,
            &s,
            Some(&all()),
            &rend_ok,
            &[RecordKind::SourceRevision],
            SelectionRequirements {
                rendition_content: true,
                ..Default::default()
            },
        )),
        "immutable-record-conflict"
    );
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 1);
    r_incompat
        .verify_selection_literal_shape(
            rend_ok.as_str(),
            &s,
            &s,
            Some(&all()),
            &rend_ok,
            SelectionRequirements {
                rendition_content: true,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 1);
    assert_eq!(
        code(r_incompat.probe_record_with_selection(
            rend_bad_shape.as_str(),
            &s,
            &s,
            Some(&all()),
            &rend_bad_shape,
            &[RecordKind::SourceRevision],
            SelectionRequirements {
                rendition_content: true,
                ..Default::default()
            },
        )),
        "evidence-unavailable"
    );
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 2);
    assert_eq!(
        code(r_incompat.verify_selection_literal_shape(
            rend_bad_shape.as_str(),
            &s,
            &s,
            Some(&all()),
            &rend_bad_shape,
            SelectionRequirements {
                rendition_content: true,
                ..Default::default()
            },
        )),
        "evidence-unavailable"
    );
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 2);

    // 5. Fallback literal-shape verifier catches wrong-shape Vocab targets cleanly.
    TYPED_LITERAL_READS.with(|c| c.set(0));
    assert_eq!(
        code(r.verify_selection_literal_shape(
            rev_bad_shape.as_str(),
            &s,
            &s,
            Some(&all()),
            &rev_bad_shape,
            SelectionRequirements {
                structured_content: true,
                ..Default::default()
            },
        )),
        "evidence-unavailable"
    );
    assert_eq!(TYPED_LITERAL_READS.with(std::cell::Cell::get), 1);
}

/// `GraphNodes` returned by `objects_in_graph` and `subjects_in_graph` keep their
/// preparation memory reservation live until dropped, so simultaneously live nested
/// results cannot exceed the configured allowance in aggregate.
#[test]
fn graph_nodes_retain_memory_charge_and_reject_nested_overflow() {
    let (_dir, s) = setup();
    let g = iri("urn:mem-g");
    let p = iri("urn:mem-p");
    let s1 = iri("urn:mem-s1");
    let o_shared = iri("urn:mem-shared");
    // Insert 40 long IRIs (~1 KiB each, ~42 KiB per result set) shared across lookups
    // so delta-vocabulary overhead stays small relative to multiple live GraphNodes.
    let pad = "x".repeat(1000);
    let mut ins = String::from("INSERT DATA { GRAPH <urn:mem-g> {\n");
    for i in 0..40 {
        ins.push_str(&format!(
            "  <urn:mem-s1> <urn:mem-p> <urn:node:{i:02}:{pad}> .\n\
             <urn:node:{i:02}:{pad}> <urn:mem-p> <urn:mem-shared> .\n"
        ));
    }
    ins.push_str("} }");
    upd(&s, &ins);

    // 1. Live GraphNodes hold memory until dropped.
    let mut r = resolver();
    let mut scans = 10_000;
    let first = r
        .objects_in_graph("k", &s, &s, &all(), &g, &s1, &p, 100, &mut scans)
        .unwrap();
    assert_eq!(first.len(), 40);
    let used_with_first = r.preparation().inner_used();
    let second = r
        .subjects_in_graph(
            "k",
            &s,
            &s,
            &all(),
            &g,
            &p,
            &Term::NamedNode(o_shared.clone()),
            100,
            &mut scans,
        )
        .unwrap();
    assert_eq!(second.len(), 40);
    let used_with_both = r.preparation().inner_used();
    let one_set = used_with_both.saturating_sub(used_with_first);
    assert!(
        one_set > 30_000,
        "second live GraphNodes must add to preparation usage: {used_with_first} -> {used_with_both}"
    );
    drop(second);
    let used_after_second_drop = r.preparation().inner_used();
    assert!(
        used_after_second_drop < used_with_both - 30_000,
        "dropping second GraphNodes must release its reservation: {used_with_both} -> {used_after_second_drop}"
    );
    drop(first);
    let base_used = r.preparation().inner_used();
    assert!(
        base_used < used_with_first - 30_000,
        "dropping first GraphNodes must release its reservation: {used_with_first} -> {base_used}"
    );

    // 2. Under an aggregate cap that comfortably fits any single lookup (including
    //    delta-vocabulary workspace) but cannot hold 6 simultaneous live GraphNodes,
    //    retaining nested results fails with incomplete-evidence, and dropping them
    //    frees the allowance so a subsequent lookup succeeds.
    let cap = base_used + one_set * 5;
    let mut tight = Resolver::new(Control::none(), cap).unwrap();
    let mut scans = 10_000;
    let mut live = Vec::new();
    let mut overflow = None;
    for _ in 0..8 {
        match tight.objects_in_graph("k", &s, &s, &all(), &g, &s1, &p, 100, &mut scans) {
            Ok(nodes) => {
                assert_eq!(nodes.len(), 40);
                live.push(nodes);
            }
            Err(e) => {
                overflow = Some(e);
                break;
            }
        }
    }
    assert!(
        !live.is_empty(),
        "at least one GraphNodes lookup must fit within cap={cap}"
    );
    let err = overflow.expect("holding nested GraphNodes live must exceed aggregate cap");
    assert_eq!(err.code(), "incomplete-evidence");
    live.clear();
    let after_drop = tight
        .subjects_in_graph(
            "k",
            &s,
            &s,
            &all(),
            &g,
            &p,
            &Term::NamedNode(o_shared),
            100,
            &mut scans,
        )
        .unwrap();
    assert_eq!(after_drop.len(), 40);
}

/// Rows in a graph denied by `GraphAccess` must not decrement `remaining_scans` or alter
/// the outcome of `subjects_in_graph` on a readable graph.
#[test]
fn subjects_in_graph_ignores_denied_graph_rows_for_scan_budget() {
    let (_dir, s) = setup();
    let allowed = iri("urn:allowed");
    let p = iri("urn:p-shared");
    let obj = Term::Literal(Literal::new_simple_literal("same-key"));
    let mut ins = String::from("INSERT DATA {\n");
    ins.push_str("  GRAPH <urn:allowed> { <urn:ok:1> <urn:p-shared> \"same-key\" . <urn:ok:2> <urn:p-shared> \"same-key\" . }\n");
    ins.push_str("  GRAPH <urn:denied> {\n");
    for i in 0..40 {
        ins.push_str(&format!(
            "    <urn:hidden:{i:02}> <urn:p-shared> \"same-key\" .\n"
        ));
    }
    ins.push_str("  }\n}");
    upd(&s, &ins);

    let access = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["urn:allowed"], &[])),
        Graphs::none(),
    ));
    let mut r = resolver();
    let mut scans = 5;
    let found = r
        .subjects_in_graph("k", &s, &s, &access, &allowed, &p, &obj, 10, &mut scans)
        .unwrap();
    assert_eq!(found.len(), 2);
    assert!(!found.is_truncated());
    assert_eq!(
        scans, 3,
        "only the 2 quads in the readable graph should consume remaining_scans"
    );
}

/// `pin_commit` keeps `has_triple`, `objects_in_graph`, and `subjects_in_graph` on one
/// historical snapshot even after newer commits advance the live branch head.
#[test]
fn pin_commit_keeps_graph_lookups_on_one_snapshot_after_head_advances() {
    let (_dir, s) = setup();
    // setup() inserted <urn:a> <urn:p> <urn:b> at commit 1 and deleted it at commit 2.
    upd(
        &s,
        &format!("INSERT DATA {{ GRAPH <{G}> {{ <urn:a> <urn:p> <urn:c> }} }}"),
    );
    let g = iri(G);
    let a = iri("urn:a");
    let p = iri("urn:p");
    let b = Term::NamedNode(iri("urn:b"));
    let c = Term::NamedNode(iri("urn:c"));

    let mut r = resolver();
    r.pin_commit(&s, &s, 1);
    assert!(r.has_triple("k", &s, &s, &all(), &g, &a, &p, &b).unwrap());
    assert!(!r.has_triple("k", &s, &s, &all(), &g, &a, &p, &c).unwrap());
    let mut scans = 100;
    let objs = r
        .objects_in_graph("k", &s, &s, &all(), &g, &a, &p, 10, &mut scans)
        .unwrap();
    assert_eq!(objs.nodes(), &[iri("urn:b")]);
    let subjs = r
        .subjects_in_graph("k", &s, &s, &all(), &g, &p, &b, 10, &mut scans)
        .unwrap();
    assert_eq!(subjs.nodes(), &[iri("urn:a")]);
}

/// `Lookups::iri` charges every owned memo key to its `Reservation` for the lifetime of
/// `Lookups`, releases it on drop, and refuses when accumulated memo keys exhaust the
/// preparation allowance even while individual `lookup_iri` calls fit.
#[test]
fn lookups_charges_memoized_iris_and_refuses_when_allowance_exhausted() {
    let (_dir, s) = setup();
    let snap = s.snapshot();
    let prep = Preparation::new(Control::none(), MEMORY_BYTES).unwrap();
    let view = all().masked_controlled(&snap, &prep).unwrap();
    let base_used = prep.inner_used();

    let long_iri = format!("urn:memo:{}", "a".repeat(2048));
    {
        let mut lookups = Lookups::new(&prep, &view).unwrap();
        let _ = lookups.iri(&long_iri).unwrap();
        let after_first = prep.inner_used();
        assert!(
            after_first >= base_used + long_iri.len() as u64,
            "memoized IRI must stay charged while Lookups lives: {base_used} -> {after_first}"
        );
        // Repeated lookup hits the memo and adds no further charge.
        let _ = lookups.iri(&long_iri).unwrap();
        assert_eq!(prep.inner_used(), after_first);
    }
    assert_eq!(
        prep.inner_used(),
        base_used,
        "dropping Lookups must release memo key charges"
    );

    // Under a tight cap where one `lookup_iri` call (~3.5 KiB for a 1 KiB IRI) fits
    // comfortably, accumulating 20 distinct 1 KiB memo keys must hit BudgetExceeded.
    let pad = "b".repeat(1000);
    let tight_cap = base_used + 12_000;
    let tight = Preparation::new(Control::none(), tight_cap).unwrap();
    let tight_view = all().masked_controlled(&snap, &tight).unwrap();
    let mut lookups = Lookups::new(&tight, &tight_view).unwrap();
    let mut succeeded = 0usize;
    let mut overflow = None;
    for i in 0..20 {
        let key = format!("urn:memo:{i:02}:{pad}");
        match lookups.iri(&key) {
            Ok(_) => succeeded += 1,
            Err(e) => {
                overflow = Some(e);
                break;
            }
        }
    }
    assert!(
        succeeded >= 1,
        "at least one 1 KiB lookup must fit within cap={tight_cap}"
    );
    assert!(
        matches!(overflow, Some(Error::BudgetExceeded(_))),
        "accumulating memo keys must fail with BudgetExceeded, got {overflow:?}"
    );
}

/// `has_any_object_in_graph` and `single_object_in_graph` report exact cardinality under
/// the caller's access policy, distinguishing absent, unique, and multi-valued objects.
#[test]
fn single_object_in_graph_distinguishes_none_one_and_many() {
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "INSERT DATA { GRAPH <urn:g> { \
           <urn:s> <urn:one> \"alpha\" . \
           <urn:s> <urn:two> \"first\" , \"second\" . \
         } }",
    );
    let g = iri("urn:g");
    let subj = iri("urn:s");
    let p_none = iri("urn:none");
    let p_one = iri("urn:one");
    let p_two = iri("urn:two");

    let mut r = resolver();
    assert!(
        !r.has_any_object_in_graph("k", &s, &s, &all(), &g, &subj, &p_none)
            .unwrap()
    );
    assert!(
        r.has_any_object_in_graph("k", &s, &s, &all(), &g, &subj, &p_one)
            .unwrap()
    );
    let none = r
        .single_object_in_graph("k", &s, &s, &all(), &g, &subj, &p_none, |t| {
            Ok(t.map(ToString::to_string))
        })
        .unwrap();
    assert_eq!(none, SingleObject::None);
    let one = r
        .single_object_in_graph("k", &s, &s, &all(), &g, &subj, &p_one, |t| {
            Ok(match t {
                Some(Term::Literal(l)) => Some(l.value().to_string()),
                _ => None,
            })
        })
        .unwrap();
    assert_eq!(one, SingleObject::One(Some("alpha".to_string())));
    let many = r
        .single_object_in_graph("k", &s, &s, &all(), &g, &subj, &p_two, |t| {
            Ok(t.map(ToString::to_string))
        })
        .unwrap();
    assert_eq!(many, SingleObject::Many);

    // A pattern protection hiding one of the two values leaves a unique visible value.
    let hide_second = Protection {
        name: "hide_second".into(),
        predicates: Some(vec!["urn:two".into()]),
        classes: None,
        subclasses: false,
        graphs: None,
        pattern: Some("?s <urn:two> ?o . FILTER(?o != \"second\")".into()),
        prefixes: Default::default(),
        hide_inferences: false,
    };
    let masked = Arc::new(GraphAccess::with_triples(
        Graphs::All,
        Graphs::All,
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(hide_second),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Default::default(),
            limits: Default::default(),
        },
    ));
    let filtered = r
        .single_object_in_graph("k", &s, &s, &masked, &g, &subj, &p_two, |t| {
            Ok(match t {
                Some(Term::Literal(l)) => Some(l.value().to_string()),
                _ => None,
            })
        })
        .unwrap();
    assert_eq!(filtered, SingleObject::One(Some("first".to_string())));
}

/// Build an authenticated operation, revision, renditions, and passages in one evidence
/// store batch and compact so `ev:normalizedText` lives in `Vocab` (enabling Phase 1
/// deferral). Each entry in `passages` is `(passage_iri, rendition_idx, start, end, digest_override)`.
fn build_deferred_passage_fixture(
    rendition_texts: &[&str],
    passages: &[(&str, usize, u64, u64, Option<Sha256Digest>)],
) -> (Store, NamedNode, Vec<NamedNode>, Vec<NamedNode>) {
    let (s, nonce) = configured_evidence_store();
    let sg = oxrdf::GraphName::NamedNode(iri("urn:ev:sources"));
    let op = iri("urn:op:deferred");
    let rev = iri("urn:rev:deferred");
    let q =
        |sub: &NamedNode, p: &str, o: Term| oxrdf::Quad::new(sub.clone(), iri(p), o, sg.clone());
    let lit = |v: &str| Term::Literal(Literal::new_simple_literal(v));
    let int_lit =
        |n: u64| Term::Literal(Literal::new_typed_literal(n.to_string(), iri(XSD_INTEGER)));

    let mut quads = vec![
        q(&op, RDF_TYPE, iri(&format!("{EV}Operation")).into()),
        q(
            &op,
            &format!("{EV}datasetId"),
            lit(&s.dataset_id().to_string()),
        ),
        q(
            &op,
            &format!("{EV}branchId"),
            lit(&s.branch_id().to_string()),
        ),
        q(&op, &format!("{EV}commit"), int_lit(1)),
        q(
            &op,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
        q(
            &rev,
            RDF_TYPE,
            iri(kind_iri(RecordKind::SourceRevision)).into(),
        ),
        q(&rev, &format!("{EV}availabilityReceipt"), op.clone().into()),
        q(
            &rev,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ),
    ];

    let mut renditions = Vec::with_capacity(rendition_texts.len());
    for (r_idx, text) in rendition_texts.iter().enumerate() {
        let rend = iri(&format!("urn:rend:deferred:{r_idx}"));
        quads.push(q(
            &rend,
            RDF_TYPE,
            iri(kind_iri(RecordKind::Rendition)).into(),
        ));
        quads.push(q(
            &rend,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ));
        quads.push(q(
            &rend,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ));
        quads.push(q(&rend, PROV_WAS_DERIVED_FROM, rev.clone().into()));
        quads.push(q(&rend, &format!("{EV}normalizedText"), lit(text)));
        renditions.push(rend);
    }

    let mut passage_iris = Vec::with_capacity(passages.len());
    for &(p_str, r_idx, start, end, digest_override) in passages {
        let pass = iri(p_str);
        let sel = iri(&format!("{p_str}#sel"));
        let rend = &renditions[r_idx];
        let digest = digest_override.unwrap_or_else(|| {
            let text = rendition_texts[r_idx];
            let slice = &text[start as usize..end as usize];
            Sha256Digest::of_bytes(slice.as_bytes(), &Control::none()).unwrap()
        });
        quads.push(q(
            &pass,
            RDF_TYPE,
            iri(kind_iri(RecordKind::Passage)).into(),
        ));
        quads.push(q(
            &pass,
            &format!("{EV}availabilityReceipt"),
            op.clone().into(),
        ));
        quads.push(q(
            &pass,
            &format!("{EV}graphProtection"),
            lit(&nonce.to_string()),
        ));
        quads.push(q(&pass, &format!("{EV}sourceRevision"), rev.clone().into()));
        quads.push(q(&pass, &format!("{OA}hasSource"), rend.clone().into()));
        quads.push(q(&pass, &format!("{OA}hasSelector"), sel.clone().into()));
        quads.push(q(&sel, &format!("{OA}start"), int_lit(start)));
        quads.push(q(&sel, &format!("{OA}end"), int_lit(end)));
        quads.push(q(
            &pass,
            &format!("{EV}textDigest"),
            lit(&digest.to_string()),
        ));
        passage_iris.push(pass);
    }

    insert_managed_quads(&s, quads);
    s.compact().unwrap();
    (s, rev, renditions, passage_iris)
}

#[test]
fn pending_passages_warm_repeated_rendition_scans_once_and_dedups() {
    let text = "alpha beta gamma delta epsilon zeta eta theta";
    let (s, rev, rends, passages) = build_deferred_passage_fixture(
        &[text],
        &[
            ("urn:pass:warm:0", 0, 0, 5, None),
            ("urn:pass:warm:1", 0, 6, 10, None),
            ("urn:pass:warm:2", 0, 11, 16, None),
            ("urn:pass:warm:3", 0, 17, 22, None),
        ],
    );

    let mut r = resolver();
    PASSAGE_TEXT_SCANS.with(|c| c.set(0));
    SIMPLE_LITERAL_READS.with(|c| c.set(0));

    // Enqueue 3 passages plus duplicates of passage 0 and 1.
    for (req_idx, p_idx) in [(1, 0), (2, 1), (3, 0), (4, 2), (5, 1)] {
        let probe = r
            .probe_record_with_selection_at(
                passages[p_idx].as_str(),
                &s,
                &s,
                Some(&all()),
                &passages[p_idx],
                &[RecordKind::Passage],
                SelectionRequirements {
                    passage_lineage: true,
                    ..Default::default()
                },
                req_idx,
            )
            .unwrap();
        assert_eq!(probe, SelectionProbe::DeferredLiteralShape);
    }
    assert_eq!(PASSAGE_TEXT_SCANS.with(std::cell::Cell::get), 0);
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 0);
    r.record_graphs
        .as_ref()
        .unwrap()
        .pending_passages
        .assert_invariants();

    // Draining yields exact deduplicated req_idx order (1, 2, 4) with a single text scan.
    let mut drained = Vec::new();
    while let Some(req_idx) = r.next_pending_passage_req_idx() {
        drained.push(req_idx);
        let outcome = r.verify_next_pending_passage(&s, &s, Some(&all()));
        outcome.result.unwrap();
        assert!(outcome.shape_confirmed);
        r.record_graphs
            .as_ref()
            .unwrap()
            .pending_passages
            .assert_invariants();
    }
    assert_eq!(drained, vec![1, 2, 4]);
    assert_eq!(PASSAGE_TEXT_SCANS.with(std::cell::Cell::get), 1);
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 1);

    // Re-probing verified passages on the warm resolver hits verified_passages with 0 new scans.
    for p in &passages[..3] {
        let probe = r
            .probe_record_with_selection_at(
                p.as_str(),
                &s,
                &s,
                Some(&all()),
                p,
                &[RecordKind::Passage],
                SelectionRequirements {
                    passage_lineage: true,
                    ..Default::default()
                },
                10,
            )
            .unwrap();
        assert_eq!(probe, SelectionProbe::Complete);
    }
    assert_eq!(r.next_pending_passage_req_idx(), None);
    assert_eq!(PASSAGE_TEXT_SCANS.with(std::cell::Cell::get), 1);
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 1);

    // Enqueue a fresh 4th passage on the same warm rendition and share a proposed-passage scan.
    let probe = r
        .probe_record_with_selection_at(
            passages[3].as_str(),
            &s,
            &s,
            Some(&all()),
            &passages[3],
            &[RecordKind::Passage],
            SelectionRequirements {
                passage_lineage: true,
                ..Default::default()
            },
            20,
        )
        .unwrap();
    assert_eq!(probe, SelectionProbe::DeferredLiteralShape);
    let proposed_digest = Sha256Digest::of_bytes(b"epsilon", &Control::none()).unwrap();
    let prop_outcome = r.verify_proposed_passages_checked(
        &s,
        &s,
        Some(&all()),
        &rends[0],
        &[ProposedPassage {
            key: "prop-0",
            revision: &rev,
            start: 23,
            end: 30,
            text_digest: proposed_digest,
            quote: Some("epsilon"),
        }],
        25,
    );
    prop_outcome.result.unwrap();
    assert_eq!(r.next_pending_passage_req_idx(), None);
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 2);
}

#[test]
fn pending_passages_many_renditions_each_scanned_once_in_req_order() {
    const RENDITIONS: usize = 48;
    const PER_RENDITION: usize = 3;
    let texts_owned: Vec<String> = (0..RENDITIONS)
        .map(|r| format!("rendition-{r:03}: partA partB partC"))
        .collect();
    let texts: Vec<&str> = texts_owned.iter().map(String::as_str).collect();
    let mut passage_specs_owned: Vec<(String, usize, u64, u64)> = Vec::new();
    for k in 0..PER_RENDITION {
        for r in 0..RENDITIONS {
            let start = 15 + (k as u64) * 6;
            passage_specs_owned.push((format!("urn:pass:many:{r}:{k}"), r, start, start + 5));
        }
    }
    let passage_specs: Vec<(&str, usize, u64, u64, Option<Sha256Digest>)> = passage_specs_owned
        .iter()
        .map(|(p, r, s, e)| (p.as_str(), *r, *s, *e, None))
        .collect();
    let (s, _rev, _rends, passages) = build_deferred_passage_fixture(&texts, &passage_specs);

    // 1. Interleaved monotonic probing across 48 renditions.
    let mut r = resolver();
    PASSAGE_TEXT_SCANS.with(|c| c.set(0));
    SIMPLE_LITERAL_READS.with(|c| c.set(0));
    for (req_idx, pass) in passages.iter().enumerate() {
        let probe = r
            .probe_record_with_selection_at(
                pass.as_str(),
                &s,
                &s,
                Some(&all()),
                pass,
                &[RecordKind::Passage],
                SelectionRequirements {
                    passage_lineage: true,
                    ..Default::default()
                },
                req_idx,
            )
            .unwrap();
        assert_eq!(probe, SelectionProbe::DeferredLiteralShape);
    }
    r.record_graphs
        .as_ref()
        .unwrap()
        .pending_passages
        .assert_invariants();

    let mut drained = Vec::new();
    while let Some(req_idx) = r.next_pending_passage_req_idx() {
        drained.push(req_idx);
        r.verify_next_pending_passage(&s, &s, Some(&all()))
            .result
            .unwrap();
    }
    assert_eq!(drained, (0..passages.len()).collect::<Vec<_>>());
    assert_eq!(PASSAGE_TEXT_SCANS.with(std::cell::Cell::get), RENDITIONS);
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), RENDITIONS);

    // 2. Out-of-order req_idx probing exercises the min-heap fallback and still drains in
    //    exact ascending req_idx order with one scan per touched rendition.
    let mut r_ooo = resolver();
    PASSAGE_TEXT_SCANS.with(|c| c.set(0));
    let ooo_reqs = [50usize, 10, 30, 20, 40, 5];
    for (i, &req_idx) in ooo_reqs.iter().enumerate() {
        let pass = &passages[i];
        r_ooo
            .probe_record_with_selection_at(
                pass.as_str(),
                &s,
                &s,
                Some(&all()),
                pass,
                &[RecordKind::Passage],
                SelectionRequirements::default(),
                req_idx,
            )
            .unwrap();
    }
    r_ooo
        .record_graphs
        .as_ref()
        .unwrap()
        .pending_passages
        .assert_invariants();
    let mut ooo_drained = Vec::new();
    while let Some(req_idx) = r_ooo.next_pending_passage_req_idx() {
        ooo_drained.push(req_idx);
        r_ooo
            .verify_next_pending_passage(&s, &s, Some(&all()))
            .result
            .unwrap();
    }
    assert_eq!(ooo_drained, vec![5, 10, 20, 30, 40, 50]);
    assert_eq!(
        PASSAGE_TEXT_SCANS.with(std::cell::Cell::get),
        ooo_reqs.len()
    );
}

#[test]
fn pending_passages_preserve_first_error_req_idx_and_revalidate_on_access_or_snapshot_change() {
    let bad_digest = Sha256Digest::of_bytes(b"wrong-content", &Control::none()).unwrap();
    let text_a = "rendition-a: hello world sample";
    let text_b = "rendition-b: alpha beta gamma";
    let (s, rev, rends, passages) = build_deferred_passage_fixture(
        &[text_a, text_b],
        &[
            // 0: valid on rend 0
            ("urn:pass:err:a0", 0, 13, 18, None),
            // 1: bad digest on rend 0 (earlier error)
            ("urn:pass:err:a1", 0, 19, 24, Some(bad_digest)),
            // 2: bad digest on rend 0 (later error)
            ("urn:pass:err:a2", 0, 25, 31, Some(bad_digest)),
            // 3: valid on rend 1
            ("urn:pass:err:b0", 1, 13, 18, None),
            // 4: bad digest on rend 1
            ("urn:pass:err:b1", 1, 19, 23, Some(bad_digest)),
        ],
    );

    // 1. Proposed-passage verification on rend 0 reports the earliest failing pending
    //    passage (`req_idx = 5`) even when a later failing passage (`req_idx = 9`) was
    //    enqueued first (out-of-order).
    let mut r = resolver();
    for (p_idx, req_idx) in [(0, 2), (2, 9), (1, 5)] {
        r.probe_record_with_selection_at(
            passages[p_idx].as_str(),
            &s,
            &s,
            Some(&all()),
            &passages[p_idx],
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            req_idx,
        )
        .unwrap();
    }
    let prop_digest = Sha256Digest::of_bytes(b"hello", &Control::none()).unwrap();
    let outcome = r.verify_proposed_passages_checked(
        &s,
        &s,
        Some(&all()),
        &rends[0],
        &[ProposedPassage {
            key: "prop-a",
            revision: &rev,
            start: 13,
            end: 18,
            text_digest: prop_digest,
            quote: Some("hello"),
        }],
        12,
    );
    assert_eq!(outcome.failed_req_idx, Some(5));
    let err = outcome.result.unwrap_err();
    assert_eq!(err.code(), "span-mismatch");
    assert!(
        err.to_string().contains("urn:pass:err:a1"),
        "expected earliest bad passage, got: {err}"
    );
    // Valid passage 0 was promoted and failing passage 1 was removed; passage 2 (req_idx=9) remains.
    assert_eq!(r.next_pending_passage_req_idx(), Some(9));

    // 2. Changed GraphAccess revalidates eagerly instead of trusting the prior view's queue.
    let mut r_access = resolver();
    let access_all = all();
    let access_other = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["urn:ev:sources", "urn:extra"], &[])),
        Graphs::none(),
    ));
    let access_denied = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["urn:unrelated"], &[])),
        Graphs::none(),
    ));
    let hide_rend_text = Protection {
        name: "hide_rend_text".into(),
        predicates: Some(vec![format!("{EV}normalizedText")]),
        classes: None,
        subclasses: false,
        graphs: None,
        pattern: None,
        prefixes: Default::default(),
        hide_inferences: false,
    };
    let access_masked = Arc::new(GraphAccess::with_triples(
        Graphs::All,
        Graphs::All,
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(hide_rend_text),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Default::default(),
            limits: Default::default(),
        },
    ));
    // Enqueue under two distinct views with cross-view ordering (req_idx 10 under access_all,
    // req_idx 4 under access_other, req_idx 12 under access_all).
    r_access
        .probe_record_with_selection_at(
            passages[0].as_str(),
            &s,
            &s,
            Some(&access_all),
            &passages[0],
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            10,
        )
        .unwrap();
    r_access
        .probe_record_with_selection_at(
            passages[3].as_str(),
            &s,
            &s,
            Some(&access_other),
            &passages[3],
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            4,
        )
        .unwrap();
    r_access
        .probe_record_with_selection_at(
            passages[4].as_str(),
            &s,
            &s,
            Some(&access_all),
            &passages[4],
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            12,
        )
        .unwrap();
    r_access
        .record_graphs
        .as_ref()
        .unwrap()
        .pending_passages
        .assert_invariants();
    // Earliest across both views is req_idx = 4 (passages[3] in access_other).
    assert_eq!(r_access.next_pending_passage_req_idx(), Some(4));
    // Total graph denial fails early in prepare_record_view without mutating the queue.
    let denied = r_access.verify_next_pending_passage(&s, &s, Some(&access_denied));
    assert_eq!(denied.result.unwrap_err().code(), "evidence-unavailable");
    assert_eq!(r_access.next_pending_passage_req_idx(), Some(4));
    // Changed GraphAccess that binds a new view detects `(view_key, index)` mismatch,
    // removes the front slot from access_other, and re-verifies eagerly under access_masked.
    let masked = r_access.verify_next_pending_passage(&s, &s, Some(&access_masked));
    assert_eq!(masked.result.unwrap_err().code(), "evidence-unavailable");
    // Remaining pending entries in access_all are still intact in order (10 then 12).
    assert_eq!(r_access.next_pending_passage_req_idx(), Some(10));
    r_access
        .verify_next_pending_passage(&s, &s, Some(&access_all))
        .result
        .unwrap();
    assert_eq!(r_access.next_pending_passage_req_idx(), Some(12));
    assert_eq!(
        r_access
            .verify_next_pending_passage(&s, &s, Some(&access_all))
            .result
            .unwrap_err()
            .code(),
        "span-mismatch"
    );
    assert_eq!(r_access.next_pending_passage_req_idx(), None);

    // 3. Advancing the live snapshot commit on an unpinned resolver triggers eager
    //    revalidation on the new snapshot without losing subsequent queued entries.
    let mut r_snap = resolver();
    r_snap
        .probe_record_with_selection_at(
            passages[0].as_str(),
            &s,
            &s,
            Some(&access_all),
            &passages[0],
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            1,
        )
        .unwrap();
    r_snap
        .probe_record_with_selection_at(
            passages[3].as_str(),
            &s,
            &s,
            Some(&access_all),
            &passages[3],
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            2,
        )
        .unwrap();
    // Advance commit sequence with an unrelated triple.
    upd(
        &s,
        "INSERT DATA { GRAPH <urn:unrelated> { <urn:x> <urn:y> <urn:z> } }",
    );
    assert_eq!(r_snap.next_pending_passage_req_idx(), Some(1));
    let out1 = r_snap.verify_next_pending_passage(&s, &s, Some(&access_all));
    out1.result.unwrap();
    assert!(!out1.shape_confirmed);
    assert_eq!(r_snap.next_pending_passage_req_idx(), Some(2));
    let out2 = r_snap.verify_next_pending_passage(&s, &s, Some(&access_all));
    out2.result.unwrap();
    assert_eq!(r_snap.next_pending_passage_req_idx(), None);
}

#[test]
fn pending_passages_pre_admit_index_growth_and_refuse_under_tight_budget() {
    let make_pending = |i: usize, rend_idx: usize, req_idx: usize| PendingPassage {
        key: format!("urn:pass:budget:{i:05}"),
        req_idx,
        passage: iri(&format!("urn:pass:budget:{i:05}")),
        graph: iri("urn:ev:sources"),
        rendition_graph: iri("urn:ev:sources"),
        span: VerifiedSpan {
            rendition: iri(&format!("urn:rend:budget:{rend_idx:04}")),
            start: 0,
            end: 5,
            text_digest: Sha256Digest::of_bytes(b"hello", &Control::none()).unwrap(),
        },
        passage_lineage: true,
        outcome: None,
    };
    let vk = ViewKey {
        dataset: Uuid::nil(),
        branch: Uuid::nil(),
        commit: 1,
    };

    // 1. Measure steady-state and peak accounting across 400 inserts over 40 renditions,
    //    verify removals + churn, and confirm full release when drained.
    let prep = Preparation::new(Control::none(), MEMORY_BYTES).unwrap();
    let base = prep.inner_used();
    let mut pq = PendingPassages::new(&prep).unwrap();
    for i in 0..400usize {
        pq.enqueue(&prep, (vk, 0), make_pending(i, i % 40, i))
            .unwrap();
        // Duplicate enqueue must add zero charge and keep invariants exact.
        let used_before_dup = prep.inner_used();
        pq.enqueue(&prep, (vk, 0), make_pending(i, i % 40, i + 10_000))
            .unwrap();
        assert_eq!(prep.inner_used(), used_before_dup);
    }
    pq.assert_invariants();
    let loaded_used = prep.inner_used();
    assert!(
        loaded_used > base + 100_000,
        "indexed pending structures must stay charged: base={base} loaded={loaded_used}"
    );
    // Drain all entries and confirm reservations return to baseline.
    while let Some(front) = pq.peek_front() {
        let _ = pq
            .take_slot(
                (front.view_key, front.view_index),
                front.slot,
                &Control::none(),
            )
            .unwrap();
    }
    pq.assert_invariants();
    assert_eq!(prep.inner_used(), base);

    // 2. Under a tight cap that fits some entries but refuses a later growth/rehash,
    //    refusal returns BudgetExceeded and leaves index state and accounting untouched.
    let tight_cap = base + (loaded_used - base) / 3;
    let tight_prep = Preparation::new(Control::none(), tight_cap).unwrap();
    let tight_base = tight_prep.inner_used();
    let mut tight_pq = PendingPassages::new(&tight_prep).unwrap();
    let mut accepted = 0usize;
    let mut refused = None;
    for i in 0..400usize {
        let used_before = tight_prep.inner_used();
        match tight_pq.enqueue(&tight_prep, (vk, 0), make_pending(i, i % 40, i)) {
            Ok(()) => accepted += 1,
            Err(e) => {
                // Refusal must leave accounting and invariants completely unchanged.
                assert_eq!(tight_prep.inner_used(), used_before);
                tight_pq.assert_invariants();
                refused = Some(e);
                break;
            }
        }
    }
    assert!(
        accepted > 10 && accepted < 400,
        "expected partial acceptance before tight cap refusal, accepted={accepted}"
    );
    assert!(
        matches!(refused, Some(Error::BudgetExceeded(_))),
        "expected BudgetExceeded on tight cap, got {refused:?}"
    );
    // Dropping releases all charged bytes back to baseline.
    drop(tight_pq);
    assert_eq!(tight_prep.inner_used(), tight_base);

    // 3. End-to-end Resolver refusal surfaces as `incomplete-evidence` under a tight cap.
    let text = "abcdefghijklmnopqrstuvwxyz0123456789";
    let specs_owned: Vec<(String, usize, u64, u64)> = (0..64)
        .map(|i| (format!("urn:pass:tight:{i:03}"), 0, 0, 5))
        .collect();
    let specs: Vec<(&str, usize, u64, u64, Option<Sha256Digest>)> = specs_owned
        .iter()
        .map(|(p, r, st, en)| (p.as_str(), *r, *st, *en, None))
        .collect();
    let (s, _rev, _rends, passages) = build_deferred_passage_fixture(&[text], &specs);
    let mut probe_r = resolver();
    probe_r
        .probe_record_with_selection_at(
            passages[0].as_str(),
            &s,
            &s,
            Some(&all()),
            &passages[0],
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            0,
        )
        .unwrap();
    let one_used = probe_r.preparation().inner_used();
    let mut tight_r = Resolver::new(Control::none(), one_used + 8_192).unwrap();
    let mut tight_err = None;
    for (req_idx, pass) in passages.iter().enumerate() {
        if let Err(e) = tight_r.probe_record_with_selection_at(
            pass.as_str(),
            &s,
            &s,
            Some(&all()),
            pass,
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            req_idx,
        ) {
            tight_err = Some(e);
            break;
        }
    }
    let err = tight_err.expect("tight Resolver budget must refuse deferred passage indexing");
    assert_eq!(err.code(), "incomplete-evidence");
}

#[test]
fn pending_passages_scale_10k_linear_no_quadratic_blowup() {
    // 1. Direct index scale test: 10,000 distinct deferred passages in one view (both
    //    single-rendition and 1,000-rendition distributions), plus 10,000 duplicate checks
    //    and full ordered drain, verifying O(1)/O(log V) operations with zero quadratic blowup.
    let digest = Sha256Digest::of_bytes(b"span", &Control::none()).unwrap();
    let vk = ViewKey {
        dataset: Uuid::nil(),
        branch: Uuid::nil(),
        commit: 1,
    };
    let graph = iri("urn:ev:sources");

    for (label, rendition_count) in [
        ("single-rendition", 1usize),
        ("many-renditions", 1_000usize),
    ] {
        let prep = Preparation::new(Control::none(), MEMORY_BYTES).unwrap();
        let prep_base = prep.inner_used();
        let mut pq = PendingPassages::new(&prep).unwrap();
        let rends: Vec<NamedNode> = (0..rendition_count)
            .map(|r| iri(&format!("urn:rend:scale:{r}")))
            .collect();
        let started = std::time::Instant::now();
        for i in 0..10_000usize {
            let p_iri = iri(&format!("urn:pass:scale:{i:05}"));
            let rend = rends[i % rendition_count].clone();
            pq.enqueue(
                &prep,
                (vk, 0),
                PendingPassage {
                    key: p_iri.as_str().to_string(),
                    req_idx: i,
                    passage: p_iri.clone(),
                    graph: graph.clone(),
                    rendition_graph: graph.clone(),
                    span: VerifiedSpan {
                        rendition: rend.clone(),
                        start: 0,
                        end: 4,
                        text_digest: digest,
                    },
                    passage_lineage: true,
                    outcome: None,
                },
            )
            .unwrap();
            // O(1) duplicate lookup.
            assert!(pq.get_by_passage(&(vk, 0), p_iri.as_str()).is_some());
        }
        // Mark outcomes per rendition via the per-rendition index.
        for rend in &rends {
            pq.set_rendition_outcomes(
                (vk, 0),
                rend.as_str(),
                PendingOutcome::Valid,
                &Control::none(),
            )
            .unwrap();
        }
        let mut drained = 0usize;
        while let Some(req_idx) = pq.next_req_idx() {
            assert_eq!(req_idx, drained);
            let front = pq.peek_front().unwrap();
            let (entry, _needs_compact) = pq
                .take_slot(
                    (front.view_key, front.view_index),
                    front.slot,
                    &Control::none(),
                )
                .unwrap()
                .unwrap();
            assert_eq!(entry.passage.req_idx, drained);
            drained += 1;
        }
        let elapsed = started.elapsed();
        assert_eq!(drained, 10_000);
        assert_eq!(prep.inner_used(), prep_base);
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "10k deferred passages ({label}) took {elapsed:?}, expected linear time"
        );
    }

    // 2. End-to-end Resolver scale test: 5,000 distinct deferred passages on one rendition
    //    probed and drained through `Resolver`, confirming 1 text scan and linear time.
    let text = "span-payload-for-5k-deferred-passages";
    let digest_5k = Sha256Digest::of_bytes(b"span", &Control::none()).unwrap();
    let specs_owned: Vec<(String, usize, u64, u64)> = (0..5_000usize)
        .map(|i| (format!("urn:pass:e2e:{i:05}"), 0, 0, 4))
        .collect();
    let specs: Vec<(&str, usize, u64, u64, Option<Sha256Digest>)> = specs_owned
        .iter()
        .map(|(p, r, st, en)| (p.as_str(), *r, *st, *en, Some(digest_5k)))
        .collect();
    let (s, _rev, _rends, passages) = build_deferred_passage_fixture(&[text], &specs);

    let mut r = resolver();
    PASSAGE_TEXT_SCANS.with(|c| c.set(0));
    SIMPLE_LITERAL_READS.with(|c| c.set(0));
    let started = std::time::Instant::now();
    for (req_idx, pass) in passages.iter().enumerate() {
        let probe = r
            .probe_record_with_selection_at(
                pass.as_str(),
                &s,
                &s,
                Some(&all()),
                pass,
                &[RecordKind::Passage],
                SelectionRequirements {
                    passage_lineage: true,
                    ..Default::default()
                },
                req_idx,
            )
            .unwrap();
        assert_eq!(probe, SelectionProbe::DeferredLiteralShape);
    }
    let mut drained = 0usize;
    while let Some(req_idx) = r.next_pending_passage_req_idx() {
        assert_eq!(req_idx, drained);
        r.verify_next_pending_passage(&s, &s, Some(&all()))
            .result
            .unwrap();
        drained += 1;
    }
    let elapsed = started.elapsed();
    assert_eq!(drained, 5_000);
    assert_eq!(PASSAGE_TEXT_SCANS.with(std::cell::Cell::get), 1);
    assert_eq!(SIMPLE_LITERAL_READS.with(std::cell::Cell::get), 1);
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "5k end-to-end deferred passages took {elapsed:?}, expected linear time"
    );
}

/// Regression test for tombstone-aware hashbrown resize admission: after deleting an entry
/// from a full 32-bucket table (`len = cap = 27`), `try_reserve(1)` doubles to 64 buckets
/// (`full_capacity + 1 = 29`), not 32 buckets (`capacity() + 1 = 28`). Both `by_passage`
/// (`HashTable`) and `by_rendition` (`HashMap`) must pre-admit the real 64-bucket overlap.
#[test]
fn pending_passages_tombstone_resize_admits_real_bucket_overlap_for_both_tables() {
    let digest = Sha256Digest::of_bytes(b"span", &Control::none()).unwrap();
    let vk = ViewKey {
        dataset: Uuid::nil(),
        branch: Uuid::nil(),
        commit: 1,
    };
    let make_pending = |i: usize, rend_idx: usize| PendingPassage {
        key: format!("urn:pass:tomb:{i:04}"),
        req_idx: i,
        passage: iri(&format!("urn:pass:tomb:{i:04}")),
        graph: iri("urn:ev:sources"),
        rendition_graph: iri("urn:ev:sources"),
        span: VerifiedSpan {
            rendition: iri(&format!("urn:rend:tomb:{rend_idx:04}")),
            start: 0,
            end: 4,
            text_digest: digest,
        },
        passage_lineage: true,
        outcome: None,
    };

    // 1. Passage `HashTable<usize>`: reach a 32-bucket table with a tombstone where
    //    `len == capacity == 27` (`growth_left == 0`), so the next enqueue doubles
    //    `by_passage` to 64 buckets (592 B) instead of staying at 32 buckets (304 B).
    let stale_passage_est = hashbrown_layout_bytes::<usize>(32).unwrap();
    let real_passage_alloc = hashbrown_layout_bytes::<usize>(64).unwrap();
    assert!(real_passage_alloc > stale_passage_est);

    let prep = Preparation::new(Control::none(), MEMORY_BYTES).unwrap();
    let mut pq = PendingPassages::new(&prep).unwrap();
    let mut next_id = 0usize;
    for _ in 0..28 {
        pq.enqueue(&prep, (vk, 0), make_pending(next_id, 0))
            .unwrap();
        next_id += 1;
    }
    let mut victim = 0usize;
    loop {
        pq.remove_slot_drop((vk, 0), victim, &Control::none())
            .unwrap();
        victim += 1;
        let view = pq.view(&(vk, 0)).unwrap();
        assert_eq!(view.by_passage.num_buckets(), 32);
        if view.by_passage.len() == view.by_passage.capacity() {
            assert_eq!(view.by_passage.len(), 27);
            assert_eq!(view.by_passage.allocation_size() as u64, stale_passage_est);
            break;
        }
        // That slot cleared to EMPTY instead of DELETED; refill to 28 and try the next slot.
        pq.enqueue(&prep, (vk, 0), make_pending(next_id, 0))
            .unwrap();
        next_id += 1;
        assert!(
            victim < 64,
            "failed to produce a tombstone in 32-bucket table"
        );
    }
    let trigger = make_pending(next_id, 0);
    let view = pq.view(&(vk, 0)).unwrap();
    let slots_delta = if view.slots.len() == view.slots.capacity() {
        (next_vec_cap(view.slots.capacity(), 4, view.slots.len() + 1).unwrap() as u64)
            * (std::mem::size_of::<Option<PendingPassage>>() as u64)
    } else {
        0
    };
    let rs = view.rendition_slots("urn:rend:tomb:0000").unwrap();
    let rend_slots_delta = if rs.slots.len() == rs.slots.capacity() {
        (next_vec_cap(rs.slots.capacity(), 1, rs.slots.len() + 1).unwrap() as u64)
            * (std::mem::size_of::<usize>() as u64)
    } else {
        0
    };
    let other_deltas = pending_payload_bytes(&trigger) + slots_delta + rend_slots_delta;

    // Cap remaining headroom to 1 byte below the real 64-bucket overlap (strictly above
    // the stale 32-bucket estimate): must refuse and leave the table intact at 32 buckets.
    let need_real = other_deltas + real_passage_alloc;
    assert!(need_real - 1 > other_deltas + stale_passage_est);
    let mut filler = prep
        .reserve(prep.available_bytes() - (need_real - 1))
        .unwrap();
    let used_before_refusal = prep.inner_used();
    let err = pq
        .enqueue(&prep, (vk, 0), make_pending(next_id, 0))
        .unwrap_err();
    assert!(matches!(err, Error::BudgetExceeded(_)), "got {err:?}");
    assert_eq!(prep.inner_used(), used_before_refusal);
    assert_eq!(pq.view(&(vk, 0)).unwrap().by_passage.num_buckets(), 32);
    pq.assert_invariants();

    // Release 1 byte so the exact 64-bucket overlap fits: succeeds and doubles to 64 buckets.
    filler.release_to(filler.bytes() - 1);
    pq.enqueue(&prep, (vk, 0), trigger).unwrap();
    drop(filler);
    let view = pq.view(&(vk, 0)).unwrap();
    assert_eq!(view.by_passage.num_buckets(), 64);
    assert_eq!(view.by_passage.allocation_size() as u64, real_passage_alloc);
    pq.assert_invariants();

    // 2. Rendition `HashMap<String, RenditionSlots, RandomState>`: reach a 32-bucket map
    //    with a tombstone where `len == capacity == 27`, then enqueue a 29th distinct
    //    rendition which doubles `by_rendition` to 64 buckets.
    let stale_rend_est = hashbrown_layout_bytes::<(String, RenditionSlots)>(32).unwrap();
    let real_rend_alloc = hashbrown_layout_bytes::<(String, RenditionSlots)>(64).unwrap();
    assert!(real_rend_alloc > stale_rend_est);

    let prep_r = Preparation::new(Control::none(), MEMORY_BYTES).unwrap();
    let mut pq_r = PendingPassages::new(&prep_r).unwrap();
    let mut next_r = 0usize;
    for _ in 0..28 {
        pq_r.enqueue(&prep_r, (vk, 0), make_pending(next_r, next_r))
            .unwrap();
        next_r += 1;
    }
    let mut victim_r = 0usize;
    loop {
        pq_r.remove_slot_drop((vk, 0), victim_r, &Control::none())
            .unwrap();
        victim_r += 1;
        let view = pq_r.view(&(vk, 0)).unwrap();
        assert_eq!(view.by_rendition.allocation_size() as u64, stale_rend_est);
        if view.by_rendition.len() == view.by_rendition.capacity() {
            assert_eq!(view.by_rendition.len(), 27);
            break;
        }
        pq_r.enqueue(&prep_r, (vk, 0), make_pending(next_r, next_r))
            .unwrap();
        next_r += 1;
        assert!(
            victim_r < 64,
            "failed to produce a tombstone in 32-bucket rendition map"
        );
    }
    let trigger_r = make_pending(next_r, next_r);
    let view_r = pq_r.view(&(vk, 0)).unwrap();
    let slots_delta_r = if view_r.slots.len() == view_r.slots.capacity() {
        (next_vec_cap(view_r.slots.capacity(), 4, view_r.slots.len() + 1).unwrap() as u64)
            * (std::mem::size_of::<Option<PendingPassage>>() as u64)
    } else {
        0
    };
    let passage_delta_r = if view_r.by_passage.len() == view_r.by_passage.capacity() {
        hashbrown_table_growth_buckets::<usize>(
            view_r.by_passage.len(),
            view_r.by_passage.num_buckets(),
            1,
        )
        .unwrap()
    } else {
        0
    };
    let other_deltas_r = pending_payload_bytes(&trigger_r)
        + slots_delta_r
        + passage_delta_r
        + (trigger_r.span.rendition.as_str().len() as u64)
        + (std::mem::size_of::<usize>() as u64);

    let need_real_r = other_deltas_r + real_rend_alloc;
    assert!(need_real_r - 1 > other_deltas_r + stale_rend_est);
    let mut filler_r = prep_r
        .reserve(prep_r.available_bytes() - (need_real_r - 1))
        .unwrap();
    let used_before_r_refusal = prep_r.inner_used();
    let err = pq_r
        .enqueue(&prep_r, (vk, 0), make_pending(next_r, next_r))
        .unwrap_err();
    assert!(matches!(err, Error::BudgetExceeded(_)), "got {err:?}");
    assert_eq!(prep_r.inner_used(), used_before_r_refusal);
    assert_eq!(
        pq_r.view(&(vk, 0)).unwrap().by_rendition.allocation_size() as u64,
        stale_rend_est
    );
    pq_r.assert_invariants();

    filler_r.release_to(filler_r.bytes() - 1);
    pq_r.enqueue(&prep_r, (vk, 0), trigger_r).unwrap();
    drop(filler_r);
    assert_eq!(
        pq_r.view(&(vk, 0)).unwrap().by_rendition.allocation_size() as u64,
        real_rend_alloc
    );
    pq_r.assert_invariants();
}

/// Regression test for live reservation continuity across `take_slot` payloads and
/// Phase 2 `PendingOutcomes` vectors during digest computation and promotion.
#[test]
fn pending_passages_keep_outcome_vectors_and_taken_payloads_charged_until_dropped() {
    let digest = Sha256Digest::of_bytes(b"span", &Control::none()).unwrap();
    let vk = ViewKey {
        dataset: Uuid::nil(),
        branch: Uuid::nil(),
        commit: 1,
    };

    // 1. `take_slot` transfers the removed passage's payload charge into `TakenPendingPassage`
    //    so it stays charged until dropped.
    let prep = Preparation::new(Control::none(), MEMORY_BYTES).unwrap();
    let base = prep.inner_used();
    let mut pq = PendingPassages::new(&prep).unwrap();
    let big_key = format!("urn:pass:big:{}", "x".repeat(4096));
    let pending = PendingPassage {
        key: big_key.clone(),
        req_idx: 0,
        passage: iri(&big_key),
        graph: iri("urn:ev:sources"),
        rendition_graph: iri("urn:ev:sources"),
        span: VerifiedSpan {
            rendition: iri("urn:rend:big"),
            start: 0,
            end: 4,
            text_digest: digest,
        },
        passage_lineage: true,
        outcome: None,
    };
    let expected_payload = pending_payload_bytes(&pending);
    pq.enqueue(&prep, (vk, 0), pending).unwrap();
    let (taken, needs_compact) = pq
        .take_slot((vk, 0), 0, &Control::none())
        .unwrap()
        .expect("slot 0 taken");
    assert!(!needs_compact);
    // Even after the view emptied and was removed, `taken._held` still charges the payload.
    assert_eq!(prep.inner_used(), base + expected_payload);
    drop(taken);
    assert_eq!(prep.inner_used(), base);

    // 1b. `remove_slot_drop` compacts without an extra uncharged rendition clone and settles
    //     its charge after dropping the entry (both when compacting and when deleting the
    //     last live slot of a rendition).
    {
        let mut pq_drop = PendingPassages::new(&prep).unwrap();
        let long_rend = format!("urn:rend:drop:{}", "r".repeat(2048));
        for i in 0..20usize {
            let p = PendingPassage {
                key: format!("urn:pass:drop:{i:02}"),
                req_idx: i,
                passage: iri(&format!("urn:pass:drop:{i:02}")),
                graph: iri("urn:ev:sources"),
                rendition_graph: iri("urn:ev:sources"),
                span: VerifiedSpan {
                    rendition: iri(&long_rend),
                    start: 0,
                    end: 4,
                    text_digest: digest,
                },
                passage_lineage: true,
                outcome: None,
            };
            pq_drop.enqueue(&prep, (vk, 0), p).unwrap();
        }
        // Remove 14 entries so live_count = 6, len = 20; the 15th removal triggers
        // compaction (5 * 4 <= 20) while remaining headroom is 0 bytes.
        for i in 0..14usize {
            pq_drop
                .remove_slot_drop((vk, 0), i, &Control::none())
                .unwrap();
        }
        let zero_headroom = prep.reserve(prep.available_bytes()).unwrap();
        pq_drop
            .remove_slot_drop((vk, 0), 14, &Control::none())
            .unwrap();
        for i in 15..20usize {
            pq_drop
                .remove_slot_drop((vk, 0), i, &Control::none())
                .unwrap();
        }
        drop(zero_headroom);
        pq_drop.assert_invariants();
        assert_eq!(prep.inner_used(), base);
    }

    // 2. Pre-admission of `PendingPassage` payload before copying `key` / IRIs during Phase 1,
    //    and exact 1-byte Phase 2 promotion peak boundary covering `PendingOutcomes` +
    //    `CachedPassage` + `TakenPendingPassage` overlap.
    const COUNT: usize = 1_500;
    let text = "phase2-outcome-budget-payload-text";
    let d_span = Sha256Digest::of_bytes(b"phase2", &Control::none()).unwrap();
    let specs_owned: Vec<(String, usize, u64, u64)> = (0..COUNT)
        .map(|i| (format!("urn:pass:p2bud:{i:04}"), 0, 0, 6))
        .collect();
    let specs: Vec<(&str, usize, u64, u64, Option<Sha256Digest>)> = specs_owned
        .iter()
        .map(|(p, r, st, en)| (p.as_str(), *r, *st, *en, Some(d_span)))
        .collect();
    let (s, rev, rends, passages) = build_deferred_passage_fixture(&[text], &specs);

    // 2a. Phase 1 rejects an over-budget request key before allocating/enqueuing `PendingPassage`.
    {
        let mut p1_r = resolver();
        p1_r.probe_record_with_selection_at(
            passages[0].as_str(),
            &s,
            &s,
            Some(&all()),
            &passages[0],
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            0,
        )
        .unwrap();
        let before_big_key = p1_r.preparation().inner_used();
        let huge_key = "k".repeat(64 * 1024);
        // Leave enough room for `Lookups` + metadata lookup (32 KiB) but less than `huge_key`.
        let p1_filler = p1_r
            .preparation()
            .reserve(p1_r.preparation().available_bytes() - 32 * 1024)
            .unwrap();
        let err = p1_r
            .probe_record_with_selection_at(
                &huge_key,
                &s,
                &s,
                Some(&all()),
                &passages[1],
                &[RecordKind::Passage],
                SelectionRequirements::default(),
                1,
            )
            .unwrap_err();
        drop(p1_filler);
        assert_eq!(err.code(), "incomplete-evidence");
        assert_eq!(p1_r.preparation().inner_used(), before_big_key);
        let rg = p1_r.record_graphs.as_ref().unwrap();
        let (&vk_idx, view) = rg.pending_passages.views.iter().next().unwrap();
        let _ = vk_idx;
        assert!(view.get_by_passage(passages[1].as_str()).is_none());
        rg.pending_passages.assert_invariants();
    }

    let proposed_digest = Sha256Digest::of_bytes(b"outcome", &Control::none()).unwrap();
    let prop_slice = [ProposedPassage {
        key: "prop-budget",
        revision: &rev,
        start: 7,
        end: 14,
        text_digest: proposed_digest,
        quote: Some("outcome"),
    }];

    // 2b. Directly verify `verify_pending_spans_in_text` keeps `PendingOutcomes` charged after return.
    let (per_slot_payload, per_slot_cache_charge) = {
        let mut scan_r = resolver();
        for (req_idx, p) in passages.iter().enumerate() {
            scan_r
                .probe_record_with_selection_at(
                    p.as_str(),
                    &s,
                    &s,
                    Some(&all()),
                    p,
                    &[RecordKind::Passage],
                    SelectionRequirements::default(),
                    req_idx,
                )
                .unwrap();
        }
        let prep_ref = scan_r.preparation().clone();
        let before_scan = prep_ref.inner_used();
        let rg = scan_r.record_graphs.as_ref().unwrap();
        let (&vk_idx, view) = rg.pending_passages.views.iter().next().unwrap();
        let _ = vk_idx;
        let sample = view.slot(0).unwrap();
        let payload_bytes = pending_payload_bytes(sample);
        let cache_charge = (sample.passage.as_str().len() as u64)
            .saturating_add(sample.graph.as_str().len() as u64)
            .saturating_add(sample.rendition_graph.as_str().len() as u64)
            .saturating_add(sample.span.rendition.as_str().len() as u64)
            .saturating_add(256);
        let rs = view.rendition_slots(rends[0].as_str()).unwrap();
        let outcomes = verify_pending_spans_in_text(text, view, rs, &prep_ref).unwrap();
        let expected_outcomes_bytes =
            (COUNT as u64) * (std::mem::size_of::<(usize, PendingOutcome)>() as u64);
        assert_eq!(outcomes.outcomes.len(), COUNT);
        assert_eq!(prep_ref.inner_used(), before_scan + expected_outcomes_bytes);
        drop(outcomes);
        assert_eq!(prep_ref.inner_used(), before_scan);
        (payload_bytes, cache_charge)
    };

    // 2c. Exact net promotion peak after per-slot queue payload credits:
    //     at slot `COUNT - 1`, `PendingOutcomes` + `literal_shape_charge` +
    //     `(COUNT - 1) * (cache_charge - payload_bytes)` + `cache_charge` (before slot
    //     `COUNT - 1`'s payload is dropped) must all be simultaneously admitted.
    let outcomes_vec_bytes =
        (COUNT as u64) * (std::mem::size_of::<(usize, PendingOutcome)>() as u64);
    let literal_shape_charge = (rends[0].as_str().len() as u64).saturating_add(96);
    let net_per_slot = per_slot_cache_charge - per_slot_payload;
    let exact_promotion_peak = outcomes_vec_bytes
        + literal_shape_charge
        + ((COUNT - 1) as u64) * net_per_slot
        + per_slot_cache_charge;

    // 1 byte short of `exact_promotion_peak`: scan completes and `COUNT - 1` passages promote,
    // hitting the exact final slot's `grow_by` admission boundary while `PendingOutcomes` is
    // still charged, leaving the final passage preserved in `pending_passages`.
    let mut tight_r = resolver();
    for (req_idx, p) in passages.iter().enumerate() {
        tight_r
            .probe_record_with_selection_at(
                p.as_str(),
                &s,
                &s,
                Some(&all()),
                p,
                &[RecordKind::Passage],
                SelectionRequirements::default(),
                req_idx,
            )
            .unwrap();
    }
    let filler = tight_r
        .preparation()
        .reserve(tight_r.preparation().available_bytes() - (exact_promotion_peak - 1))
        .unwrap();
    let tight_out = tight_r.verify_proposed_passages_checked(
        &s,
        &s,
        Some(&all()),
        &rends[0],
        &prop_slice,
        COUNT,
    );
    drop(filler);
    assert!(
        tight_out.shape_confirmed,
        "scan phase must succeed before hitting the final promotion boundary"
    );
    assert_eq!(tight_out.result.unwrap_err().code(), "incomplete-evidence");
    let tight_rg = tight_r.record_graphs.as_ref().unwrap();
    let tight_cached = tight_rg
        .verified_passages
        .values()
        .map(BTreeMap::len)
        .sum::<usize>();
    assert_eq!(
        tight_cached,
        COUNT - 1,
        "must reach the exact final promotion admission boundary (cached {tight_cached} of {COUNT})"
    );
    assert_eq!(
        tight_r.next_pending_passage_req_idx(),
        Some(COUNT - 1),
        "final uncached passage must stay in pending_passages after admission refusal"
    );
    tight_rg.pending_passages.assert_invariants();

    // Supplying the missing 1 byte (`exact_promotion_peak`) promotes all `COUNT` passages cleanly.
    let mut ok_r = resolver();
    for (req_idx, p) in passages.iter().enumerate() {
        ok_r.probe_record_with_selection_at(
            p.as_str(),
            &s,
            &s,
            Some(&all()),
            p,
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            req_idx,
        )
        .unwrap();
    }
    let ok_filler = ok_r
        .preparation()
        .reserve(ok_r.preparation().available_bytes() - exact_promotion_peak)
        .unwrap();
    ok_r.verify_proposed_passages_checked(&s, &s, Some(&all()), &rends[0], &prop_slice, COUNT)
        .result
        .unwrap();
    drop(ok_filler);
    let ok_rg = ok_r.record_graphs.as_ref().unwrap();
    let ok_cached = ok_rg
        .verified_passages
        .values()
        .map(BTreeMap::len)
        .sum::<usize>();
    assert_eq!(ok_cached, COUNT);
    assert_eq!(ok_r.next_pending_passage_req_idx(), None);
    ok_rg.pending_passages.assert_invariants();
}

/// Regression test for bounded cancellation polling inside bulk queue walks and immediate
/// stop during `promote_pending`, preserving full index and front coherence on interruption.
#[test]
fn pending_passages_poll_cancellation_in_bulk_walks_and_stop_promotion_immediately() {
    let digest = Sha256Digest::of_bytes(b"span", &Control::none()).unwrap();
    let vk = ViewKey {
        dataset: Uuid::nil(),
        branch: Uuid::nil(),
        commit: 1,
    };
    let make_pending = |i: usize, req_idx: usize| PendingPassage {
        key: format!("urn:pass:cancel:{i:05}"),
        req_idx,
        passage: iri(&format!("urn:pass:cancel:{i:05}")),
        graph: iri("urn:ev:sources"),
        rendition_graph: iri("urn:ev:sources"),
        span: VerifiedSpan {
            rendition: iri("urn:rend:cancel"),
            start: 0,
            end: 4,
            text_digest: digest,
        },
        passage_lineage: true,
        outcome: None,
    };

    // 1. Sparse vacant-slot cursor skipping polls cancellation and leaves the front coherent.
    let prep = Preparation::new(Control::none(), MEMORY_BYTES).unwrap();
    let mut pq = PendingPassages::new(&prep).unwrap();
    for i in 0..4_096usize {
        pq.enqueue(&prep, (vk, 0), make_pending(i, i)).unwrap();
    }
    for i in 1..4_095usize {
        pq.remove_slot_drop((vk, 0), i, &Control::none()).unwrap();
    }
    let cancel_flag = Arc::new(AtomicBool::new(true));
    let cancel_ctl = Control::with_cancel(cancel_flag.clone());
    let err = pq
        .take_slot((vk, 0), 0, &cancel_ctl)
        .err()
        .expect("cancelled");
    assert!(matches!(err, Error::Cancelled), "got {err:?}");
    assert_eq!(pq.next_req_idx(), Some(0));
    pq.assert_invariants();

    // Clearing cancellation lets the sparse drain complete cleanly to slot 4095.
    cancel_flag.store(false, std::sync::atomic::Ordering::SeqCst);
    let (taken0, _needs_compact) = pq
        .take_slot((vk, 0), 0, &cancel_ctl)
        .unwrap()
        .expect("slot 0 taken");
    assert_eq!(taken0.passage.req_idx, 0);
    assert_eq!(pq.next_req_idx(), Some(4_095));
    pq.assert_invariants();

    // 2. Out-of-order heap construction polls cancellation and leaves the view unchanged.
    let cancel_flag2 = Arc::new(AtomicBool::new(false));
    let prep2 = Preparation::new(Control::with_cancel(cancel_flag2.clone()), MEMORY_BYTES).unwrap();
    let mut pq2 = PendingPassages::new(&prep2).unwrap();
    for i in 1..=2_048usize {
        pq2.enqueue(&prep2, (vk, 0), make_pending(i, i)).unwrap();
    }
    cancel_flag2.store(true, std::sync::atomic::Ordering::SeqCst);
    // Out-of-order req_idx = 0 triggers heap construction over 2,048 live slots;
    // `Preparation::reserve` or the heap loop must abort with Cancelled without mutating.
    let err2 = pq2
        .enqueue(&prep2, (vk, 0), make_pending(99_999, 0))
        .unwrap_err();
    assert!(matches!(err2, Error::Cancelled), "got {err2:?}");
    assert_eq!(pq2.next_req_idx(), Some(1));
    assert!(pq2.view(&(vk, 0)).unwrap().out_of_order.is_none());
    pq2.assert_invariants();

    // 3. Cancellation arriving at `grow_by` inside `cache_and_remove_pending_slot` stops
    //    `promote_pending` immediately and preserves the uncached passage in `pending_passages`.
    const PROMOTE_N: usize = 64;
    let text = "cancel-promote-immediately-payload";
    let d_span = Sha256Digest::of_bytes(b"cancel", &Control::none()).unwrap();
    let specs_owned: Vec<(String, usize, u64, u64)> = (0..PROMOTE_N)
        .map(|i| (format!("urn:pass:promcancel:{i:03}"), 0, 0, 6))
        .collect();
    let specs: Vec<(&str, usize, u64, u64, Option<Sha256Digest>)> = specs_owned
        .iter()
        .map(|(p, r, st, en)| (p.as_str(), *r, *st, *en, Some(d_span)))
        .collect();
    let (s, rev, rends, passages) = build_deferred_passage_fixture(&[text], &specs);

    let prom_cancel = Arc::new(AtomicBool::new(false));
    let mut r = Resolver::new(Control::with_cancel(prom_cancel.clone()), MEMORY_BYTES).unwrap();
    for (req_idx, p) in passages.iter().enumerate() {
        r.probe_record_with_selection_at(
            p.as_str(),
            &s,
            &s,
            Some(&all()),
            p,
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            req_idx,
        )
        .unwrap();
    }
    CANCEL_CACHE_GROW_AT.with(|c| *c.borrow_mut() = Some((5, prom_cancel.clone())));
    let prop_digest = Sha256Digest::of_bytes(b"promote", &Control::none()).unwrap();
    let outcome = r.verify_proposed_passages_checked(
        &s,
        &s,
        Some(&all()),
        &rends[0],
        &[ProposedPassage {
            key: "prop-cancel",
            revision: &rev,
            start: 7,
            end: 14,
            text_digest: prop_digest,
            quote: Some("promote"),
        }],
        PROMOTE_N,
    );
    CANCEL_CACHE_GROW_AT.with(|c| *c.borrow_mut() = None);
    assert!(
        matches!(outcome.result, Err(Error::Cancelled)),
        "expected Error::Cancelled, got {:?}",
        outcome.result
    );
    let rg = r.record_graphs.as_ref().unwrap();
    let cached_count = rg
        .verified_passages
        .values()
        .map(BTreeMap::len)
        .sum::<usize>();
    assert_eq!(
        cached_count, 5,
        "promotion must stop immediately on grow_by cancellation after 5 slots"
    );
    assert_eq!(
        r.next_pending_passage_req_idx(),
        Some(5),
        "slot 5 must NOT be consumed when cache admission is cancelled"
    );
    rg.pending_passages.assert_invariants();

    // 4. Cancellation arriving during post-removal compaction inside `cache_and_remove_pending_slot`
    //    must keep the already-taken passage safely committed in `verified_passages`.
    {
        let compact_cancel = Arc::new(AtomicBool::new(false));
        let mut cr =
            Resolver::new(Control::with_cancel(compact_cancel.clone()), MEMORY_BYTES).unwrap();
        for (req_idx, p) in passages.iter().take(20).enumerate() {
            cr.probe_record_with_selection_at(
                p.as_str(),
                &s,
                &s,
                Some(&all()),
                p,
                &[RecordKind::Passage],
                SelectionRequirements::default(),
                req_idx,
            )
            .unwrap();
        }
        let (view_key, view_idx) = *cr
            .record_graphs
            .as_ref()
            .unwrap()
            .pending_passages
            .views
            .keys()
            .next()
            .unwrap();
        // Remove 14 of 20 slots so live_count = 6, rs.slots.len() = 20.
        // Caching slot 14 drops live_count to 5 (5 * 4 <= 20), triggering compaction.
        for slot in 0..14usize {
            cr.record_graphs
                .as_mut()
                .unwrap()
                .pending_passages
                .remove_slot_drop((view_key, view_idx), slot, &Control::none())
                .unwrap();
        }
        CANCEL_COMPACT_FLAG.with(|c| *c.borrow_mut() = Some(compact_cancel.clone()));
        let err = cr
            .cache_and_remove_pending_slot(view_key, view_idx, 14)
            .unwrap_err();
        CANCEL_COMPACT_FLAG.with(|c| *c.borrow_mut() = None);
        assert!(matches!(err, Error::Cancelled), "got {err:?}");
        let rg = cr.record_graphs.as_ref().unwrap();
        assert!(
            rg.verified_passages
                .get(&(view_key, view_idx))
                .is_some_and(|m| m.contains_key(passages[14].as_str())),
            "removed passage must already be committed to verified_passages when post-removal compaction cancels"
        );
        assert!(
            rg.pending_passages
                .get_slot((view_key, view_idx), 14)
                .is_none()
        );
        assert_eq!(cr.next_pending_passage_req_idx(), Some(15));
        rg.pending_passages.assert_invariants();
    }

    // 5. Rendition scan walks (standalone and mixed, offset collection and verification pass)
    //    must poll cancellation before skipping large prefixes of already-resolved slots.
    {
        const WALK_N: usize = 3_072;
        let walk_text = "rendition-scan-resolved-prefix-cancellation";
        let walk_d = Sha256Digest::of_bytes(b"rend", &Control::none()).unwrap();
        let walk_specs_owned: Vec<(String, usize, u64, u64)> = (0..WALK_N)
            .map(|i| (format!("urn:pass:walk:{i:04}"), 0, 0, 4))
            .collect();
        let walk_specs: Vec<(&str, usize, u64, u64, Option<Sha256Digest>)> = walk_specs_owned
            .iter()
            .map(|(p, r, st, en)| (p.as_str(), *r, *st, *en, Some(walk_d)))
            .collect();
        let (ws, wrev, wrends, wpassages) =
            build_deferred_passage_fixture(&[walk_text], &walk_specs);
        let walk_prop = [ProposedPassage {
            key: "walk-prop",
            revision: &wrev,
            start: 10,
            end: 14,
            text_digest: Sha256Digest::of_bytes(b"scan", &Control::none()).unwrap(),
            quote: Some("scan"),
        }];

        let build_prefixed_resolver = |flag: Arc<AtomicBool>| -> Resolver {
            let mut wr = Resolver::new(Control::with_cancel(flag), MEMORY_BYTES).unwrap();
            for (req_idx, p) in wpassages.iter().enumerate() {
                wr.probe_record_with_selection_at(
                    p.as_str(),
                    &ws,
                    &ws,
                    Some(&all()),
                    p,
                    &[RecordKind::Passage],
                    SelectionRequirements::default(),
                    req_idx,
                )
                .unwrap();
            }
            let rg = wr.record_graphs.as_mut().unwrap();
            let (&vk_idx, _) = rg.pending_passages.views.iter().next().unwrap();
            for slot in 0..(WALK_N - 1) {
                rg.pending_passages
                    .set_outcome(vk_idx, slot, PendingOutcome::Valid);
            }
            wr
        };

        for kind in [
            ScanWalkKind::StandaloneOffsets,
            ScanWalkKind::StandaloneVerify,
            ScanWalkKind::MixedOffsets,
            ScanWalkKind::MixedVerify,
        ] {
            let flag = Arc::new(AtomicBool::new(false));
            let mut wr = build_prefixed_resolver(flag.clone());
            CANCEL_SCAN_WALK.with(|c| *c.borrow_mut() = Some((kind, 1024, flag.clone())));
            let res = match kind {
                ScanWalkKind::StandaloneOffsets | ScanWalkKind::StandaloneVerify => {
                    let prep_ref = wr.preparation().clone();
                    let rg = wr.record_graphs.as_ref().unwrap();
                    let (_, view) = rg.pending_passages.views.iter().next().unwrap();
                    let rs = view.rendition_slots(wrends[0].as_str()).unwrap();
                    verify_pending_spans_in_text(walk_text, view, rs, &prep_ref).map(|_| ())
                }
                ScanWalkKind::MixedOffsets | ScanWalkKind::MixedVerify => {
                    wr.verify_proposed_passages_checked(
                        &ws,
                        &ws,
                        Some(&all()),
                        &wrends[0],
                        &walk_prop,
                        WALK_N,
                    )
                    .result
                }
            };
            let hook_consumed = CANCEL_SCAN_WALK.with(|c| c.borrow_mut().take().is_none());
            assert!(
                hook_consumed,
                "expected walk hook at step 1024 inside resolved prefix to trigger"
            );
            assert!(
                matches!(res, Err(Error::Cancelled)),
                "expected Error::Cancelled during resolved-prefix walk, got {res:?}"
            );
            let rg = wr.record_graphs.as_ref().unwrap();
            let (&vk_idx, _) = rg.pending_passages.views.iter().next().unwrap();
            assert!(
                rg.pending_passages
                    .get_slot(vk_idx, WALK_N - 1)
                    .unwrap()
                    .outcome
                    .is_none(),
                "unresolved tail slot must remain unresolved when walk cancels mid-prefix"
            );
        }
    }
}

/// Regression test for O(1) `GraphAccess` indexing inside `Resolver::view` across many
/// distinct access policies at one commit, avoiding O(V^2) linear access scans while
/// preserving value-equality reuse and access/snapshot revalidation.
#[test]
fn resolver_view_lookup_scales_linearly_across_many_access_policies_at_one_commit() {
    const ACCESS_COUNT: usize = 128;
    let text = "many-access-views-same-commit";
    let d_span = Sha256Digest::of_bytes(b"many", &Control::none()).unwrap();
    let specs_owned: Vec<(String, usize, u64, u64)> = (0..ACCESS_COUNT)
        .map(|i| (format!("urn:pass:multiaccess:{i:03}"), 0, 0, 4))
        .collect();
    let specs: Vec<(&str, usize, u64, u64, Option<Sha256Digest>)> = specs_owned
        .iter()
        .map(|(p, r, st, en)| (p.as_str(), *r, *st, *en, Some(d_span)))
        .collect();
    let (s, _rev, _rends, passages) = build_deferred_passage_fixture(&[text], &specs);

    let accesses: Vec<Arc<GraphAccess>> = (0..ACCESS_COUNT)
        .map(|i| {
            let extra = format!("urn:extra:policy:{i:03}");
            Arc::new(GraphAccess::graphs(
                Graphs::Only(GraphRule::new(["urn:ev:sources", extra.as_str()], &[])),
                Graphs::none(),
            ))
        })
        .collect();

    let mut r = resolver();
    VIEW_ACCESS_COMPARISONS.with(|c| c.set(0));
    // Phase 1: probe 1 deferred passage per distinct access policy at the same commit.
    for (i, (pass, access)) in passages.iter().zip(&accesses).enumerate() {
        let probe = r
            .probe_record_with_selection_at(
                pass.as_str(),
                &s,
                &s,
                Some(access),
                pass,
                &[RecordKind::Passage],
                SelectionRequirements::default(),
                i,
            )
            .unwrap();
        assert_eq!(probe, SelectionProbe::DeferredLiteralShape);
    }
    let probe_comparisons = VIEW_ACCESS_COMPARISONS.with(std::cell::Cell::get);
    assert!(
        probe_comparisons <= ACCESS_COUNT * 4,
        "expected O(V) comparisons while building {ACCESS_COUNT} views, got {probe_comparisons}"
    );
    assert_eq!(r.views.len(), 1);
    let bucket_len = r.views.values().next().unwrap().entries.len();
    assert_eq!(bucket_len, ACCESS_COUNT);

    // Phase 2: drain all 128 deferred passages across all 128 distinct access policies.
    VIEW_ACCESS_COMPARISONS.with(|c| c.set(0));
    for (i, access) in accesses.iter().enumerate() {
        assert_eq!(r.next_pending_passage_req_idx(), Some(i));
        r.verify_next_pending_passage(&s, &s, Some(access))
            .result
            .unwrap();
    }
    assert_eq!(r.next_pending_passage_req_idx(), None);
    let drain_comparisons = VIEW_ACCESS_COMPARISONS.with(std::cell::Cell::get);
    assert!(
        drain_comparisons <= ACCESS_COUNT * 4,
        "expected O(V) comparisons while draining {ACCESS_COUNT} distinct-access views, got {drain_comparisons}"
    );

    // Value-equal fresh Arc<GraphAccess> instances reuse existing view indices in O(1)
    // without allocating duplicate cached views.
    VIEW_ACCESS_COMPARISONS.with(|c| c.set(0));
    for (i, pass) in passages.iter().enumerate() {
        let extra = format!("urn:extra:policy:{i:03}");
        let fresh_equal_access = Arc::new(GraphAccess::graphs(
            Graphs::Only(GraphRule::new(["urn:ev:sources", extra.as_str()], &[])),
            Graphs::none(),
        ));
        let probe = r
            .probe_record_with_selection_at(
                pass.as_str(),
                &s,
                &s,
                Some(&fresh_equal_access),
                pass,
                &[RecordKind::Passage],
                SelectionRequirements::default(),
                i,
            )
            .unwrap();
        assert_eq!(probe, SelectionProbe::Complete);
    }
    let reuse_comparisons = VIEW_ACCESS_COMPARISONS.with(std::cell::Cell::get);
    assert!(
        reuse_comparisons <= ACCESS_COUNT * 4,
        "expected O(V) comparisons for value-equal access reuse, got {reuse_comparisons}"
    );
    assert_eq!(
        r.views.values().next().unwrap().entries.len(),
        ACCESS_COUNT,
        "value-equal accesses must reuse existing cached views"
    );
}

/// Regression test verifying that a second mixed verification on the same rendition does
/// not discard an uncached `Valid` suffix left behind by an earlier stopped promotion,
/// and that `cache_and_remove_pending_slot` reports the original key on refusal without
/// copying it before admission.
#[test]
fn pending_passages_second_mixed_verification_preserves_uncached_valid_suffix() {
    const INITIAL_N: usize = 10;
    let text = "preserve-uncached-valid-suffix-across-mixed-calls";
    let d_span = Sha256Digest::of_bytes(b"preserve", &Control::none()).unwrap();
    let specs_owned: Vec<(String, usize, u64, u64)> = (0..=INITIAL_N)
        .map(|i| (format!("urn:pass:suffix:{i:02}"), 0, 0, 8))
        .collect();
    let specs: Vec<(&str, usize, u64, u64, Option<Sha256Digest>)> = specs_owned
        .iter()
        .map(|(p, r, st, en)| (p.as_str(), *r, *st, *en, Some(d_span)))
        .collect();
    let (s, rev, rends, passages) = build_deferred_passage_fixture(&[text], &specs);

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let mut r = Resolver::new(Control::with_cancel(cancel_flag.clone()), MEMORY_BYTES).unwrap();
    for (req_idx, p) in passages.iter().take(INITIAL_N).enumerate() {
        r.probe_record_with_selection_at(
            p.as_str(),
            &s,
            &s,
            Some(&all()),
            p,
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            req_idx,
        )
        .unwrap();
    }

    let prop_digest = Sha256Digest::of_bytes(b"uncached", &Control::none()).unwrap();
    let prop_slice = [ProposedPassage {
        key: "prop-suffix",
        revision: &rev,
        start: 9,
        end: 17,
        text_digest: prop_digest,
        quote: Some("uncached"),
    }];

    // First mixed call stops at slot 3's cache admission, leaving slots 3..INITIAL_N live
    // in `pending_passages` with `outcome = Some(PendingOutcome::Valid)` and no cache entry.
    CANCEL_CACHE_GROW_AT.with(|c| *c.borrow_mut() = Some((3, cancel_flag.clone())));
    let first =
        r.verify_proposed_passages_checked(&s, &s, Some(&all()), &rends[0], &prop_slice, INITIAL_N);
    CANCEL_CACHE_GROW_AT.with(|c| *c.borrow_mut() = None);
    assert!(matches!(first.result, Err(Error::Cancelled)));
    assert_eq!(r.next_pending_passage_req_idx(), Some(3));

    // Clear cancellation, defer one new passage on the same rendition, and run a second
    // mixed verification. It must promote only the newly scanned passage and keep the
    // earlier uncached `Valid` suffix intact and drainable.
    cancel_flag.store(false, std::sync::atomic::Ordering::SeqCst);
    let new_key = format!("urn:key:long-suffix:{}", "k".repeat(4096));
    r.probe_record_with_selection_at(
        &new_key,
        &s,
        &s,
        Some(&all()),
        &passages[INITIAL_N],
        &[RecordKind::Passage],
        SelectionRequirements::default(),
        INITIAL_N,
    )
    .unwrap();

    // Also verify `cache_and_remove_pending_slot` reports the original key on refusal
    // without allocating a duplicate copy when remaining headroom is zero.
    {
        let (vk, vidx) = *r
            .record_graphs
            .as_ref()
            .unwrap()
            .pending_passages
            .views
            .keys()
            .next()
            .unwrap();
        let new_slot = INITIAL_N;
        let zero_headroom = r
            .preparation()
            .reserve(r.preparation().available_bytes())
            .unwrap();
        let err = r
            .cache_and_remove_pending_slot(vk, vidx, new_slot)
            .unwrap_err();
        drop(zero_headroom);
        assert_eq!(err.code(), "incomplete-evidence");
        assert!(
            err.to_string().contains(&new_key),
            "refusal diagnostic must borrow the queued key"
        );
        assert!(
            r.record_graphs
                .as_ref()
                .unwrap()
                .pending_passages
                .get_slot((vk, vidx), new_slot)
                .is_some(),
            "refused slot must remain queued"
        );
    }

    r.verify_proposed_passages_checked(&s, &s, Some(&all()), &rends[0], &prop_slice, INITIAL_N + 1)
        .result
        .unwrap();

    let rg = r.record_graphs.as_ref().unwrap();
    let cached_after_second = rg
        .verified_passages
        .values()
        .map(BTreeMap::len)
        .sum::<usize>();
    assert_eq!(
        cached_after_second, 4,
        "only slots 0..3 plus newly scanned slot 10 should be cached"
    );
    assert_eq!(
        r.next_pending_passage_req_idx(),
        Some(3),
        "uncached Valid suffix 3..10 must NOT be deleted by second mixed verification"
    );
    rg.pending_passages.assert_invariants();

    // Drain the preserved uncached Valid suffix via standalone drain with zero extra scans;
    // every slot transfers into `verified_passages`.
    PASSAGE_TEXT_SCANS.with(|c| c.set(0));
    while r.next_pending_passage_req_idx().is_some() {
        r.verify_next_pending_passage(&s, &s, Some(&all()))
            .result
            .unwrap();
    }
    assert_eq!(PASSAGE_TEXT_SCANS.with(std::cell::Cell::get), 0);
    let rg = r.record_graphs.as_ref().unwrap();
    let total_cached = rg
        .verified_passages
        .values()
        .map(BTreeMap::len)
        .sum::<usize>();
    assert_eq!(total_cached, INITIAL_N + 1);
    rg.pending_passages.assert_invariants();
}

/// Regression test verifying that if another resolver call (`verify_passage_reference`)
/// caches a passage in the same view while its already-`Valid` pending slot survives an
/// interrupted promotion, draining that redundant slot consumes it without reserving or
/// retaining a second cache charge (even under zero remaining headroom).
#[test]
fn pending_passages_already_cached_slot_drains_without_double_charging() {
    const INITIAL_N: usize = 5;
    let text = "no-double-charge-when-cached-eagerly";
    let d_span = Sha256Digest::of_bytes(b"double", &Control::none()).unwrap();
    let specs_owned: Vec<(String, usize, u64, u64)> = (0..=INITIAL_N)
        .map(|i| (format!("urn:pass:dedupcache:{i:02}"), 0, 3, 9))
        .collect();
    let specs: Vec<(&str, usize, u64, u64, Option<Sha256Digest>)> = specs_owned
        .iter()
        .map(|(p, r, st, en)| (p.as_str(), *r, *st, *en, Some(d_span)))
        .collect();
    let (s, rev, rends, passages) = build_deferred_passage_fixture(&[text], &specs);

    let cancel_flag = Arc::new(AtomicBool::new(false));
    let mut r = Resolver::new(Control::with_cancel(cancel_flag.clone()), MEMORY_BYTES).unwrap();
    for (req_idx, p) in passages.iter().take(INITIAL_N).enumerate() {
        r.probe_record_with_selection_at(
            p.as_str(),
            &s,
            &s,
            Some(&all()),
            p,
            &[RecordKind::Passage],
            SelectionRequirements::default(),
            req_idx,
        )
        .unwrap();
    }

    let prop_digest = Sha256Digest::of_bytes(b"charge", &Control::none()).unwrap();
    let prop_slice = [ProposedPassage {
        key: "prop-dedup-cache",
        revision: &rev,
        start: 10,
        end: 16,
        text_digest: prop_digest,
        quote: Some("charge"),
    }];

    // 1. Interrupt mixed promotion at slot 2 so slots 2..INITIAL_N remain live with
    //    `outcome = Some(PendingOutcome::Valid)` and no entry in `verified_passages`.
    CANCEL_CACHE_GROW_AT.with(|c| *c.borrow_mut() = Some((2, cancel_flag.clone())));
    let first =
        r.verify_proposed_passages_checked(&s, &s, Some(&all()), &rends[0], &prop_slice, INITIAL_N);
    CANCEL_CACHE_GROW_AT.with(|c| *c.borrow_mut() = None);
    assert!(matches!(first.result, Err(Error::Cancelled)));
    assert_eq!(r.next_pending_passage_req_idx(), Some(2));

    // 2. Clear cancellation and eagerly cache `passages[2]` via `verify_passage_reference`
    //    in the same view, leaving slot 2 live in `pending_passages`.
    cancel_flag.store(false, std::sync::atomic::Ordering::SeqCst);
    r.verify_passage_reference(
        passages[2].as_str(),
        &s,
        &s,
        Some(&all()),
        &passages[2],
        &rev,
        &rends[0],
    )
    .unwrap();

    // 3. Defer one more passage on the same rendition and complete a second mixed
    //    verification; slot 2 still survives in `pending_passages`.
    r.probe_record_with_selection_at(
        passages[INITIAL_N].as_str(),
        &s,
        &s,
        Some(&all()),
        &passages[INITIAL_N],
        &[RecordKind::Passage],
        SelectionRequirements::default(),
        INITIAL_N,
    )
    .unwrap();
    r.verify_proposed_passages_checked(&s, &s, Some(&all()), &rends[0], &prop_slice, INITIAL_N + 1)
        .result
        .unwrap();
    assert_eq!(r.next_pending_passage_req_idx(), Some(2));

    let (vk, vidx) = *r
        .record_graphs
        .as_ref()
        .unwrap()
        .pending_passages
        .views
        .keys()
        .next()
        .unwrap();
    let slot2_payload = pending_payload_bytes(
        r.record_graphs
            .as_ref()
            .unwrap()
            .pending_passages
            .get_slot((vk, vidx), 2)
            .unwrap(),
    );
    let rg_held_before = r.record_graphs.as_ref().unwrap()._held.bytes();
    let used_before = r.preparation().inner_used();

    // 4. Drain slot 2 with ZERO remaining headroom: must succeed without reserving a
    //    duplicate cache charge, keeping `rg._held` unchanged and releasing slot 2's
    //    queue payload charge.
    let zero_headroom = r
        .preparation()
        .reserve(r.preparation().available_bytes())
        .unwrap();
    r.verify_next_pending_passage(&s, &s, Some(&all()))
        .result
        .unwrap();
    drop(zero_headroom);

    let rg = r.record_graphs.as_ref().unwrap();
    assert_eq!(
        rg._held.bytes(),
        rg_held_before,
        "already-cached slot must not add a second cache charge to rg._held"
    );
    assert_eq!(
        r.preparation().inner_used(),
        used_before - slot2_payload,
        "draining already-cached slot must release its pending payload charge"
    );
    assert!(
        rg.verified_passages
            .get(&(vk, vidx))
            .is_some_and(|m| m.contains_key(passages[2].as_str()))
    );
    assert_eq!(r.next_pending_passage_req_idx(), Some(3));
    rg.pending_passages.assert_invariants();

    // 5. Remaining preserved slots drain cleanly with zero extra text scans.
    PASSAGE_TEXT_SCANS.with(|c| c.set(0));
    while r.next_pending_passage_req_idx().is_some() {
        r.verify_next_pending_passage(&s, &s, Some(&all()))
            .result
            .unwrap();
    }
    assert_eq!(PASSAGE_TEXT_SCANS.with(std::cell::Cell::get), 0);
    let rg = r.record_graphs.as_ref().unwrap();
    let total_cached = rg
        .verified_passages
        .values()
        .map(BTreeMap::len)
        .sum::<usize>();
    assert_eq!(total_cached, INITIAL_N + 1);
    rg.pending_passages.assert_invariants();
}
