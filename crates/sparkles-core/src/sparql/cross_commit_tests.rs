//! Reuse of RDFS graph schemas, query results and algorithm projections across commits
//! that a bounded walk of the deltas proves cannot change them.

use crate::id::Id;
use crate::sparql::cache::{self, Atom, Footprint, Graphs, PROOF_MAX_QUADS, Pin};
use crate::sparql::rdfs::{RdfsOnRead, SchemaSource, schema_of_graph};
use crate::sparql::{PlanInfo, QueryOptions, query, update::update};
use crate::store::{Snapshot, Store, StoreOptions};
use oxrdf::{NamedNode, Term};
use std::sync::Arc;

const SUB: &str = "http://www.w3.org/2000/01/rdf-schema#subClassOf";
const RANGE: &str = "http://www.w3.org/2000/01/rdf-schema#range";

/// Set in the process that [`alone`] starts.
const ALONE: &str = "SPARKLES_CROSS_COMMIT_ALONE";

/// Whether this process runs only the calling test, named `test`. Otherwise run it in a
/// process of its own, check that it passed there and answer `false`, and the caller
/// returns. The projection cache and its bounded queue of anchors belong to the process,
/// so a test under `cargo test` that projects many graphs at the same time can evict the
/// anchor another test expects to reuse.
fn alone(test: &str) -> bool {
    if std::env::var_os(ALONE).is_some() {
        return true;
    }
    let path = format!("sparql::cache::cross_commit_tests::{test}");
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", &path, "--test-threads", "1"])
        .env(ALONE, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains(" 1 passed"),
        "{stdout}{}",
        String::from_utf8_lossy(&out.stderr)
    );
    false
}

fn store() -> Store {
    Store::in_memory(StoreOptions {
        result_cache_min_ms: 0.0,
        ..Default::default()
    })
}

fn run(s: &Store, text: &str) {
    update(s, text, &QueryOptions::default()).unwrap_or_else(|e| panic!("{text}: {e}"));
}

fn masked(s: &Store) -> Arc<Snapshot> {
    use crate::access::triples::{Caller, Limits, Protection, Rule, TripleRules};
    use crate::access::{GraphAccess, Graphs as Access};
    let view = GraphAccess::with_triples(
        Access::All,
        Access::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(Protection {
                    name: "secret".into(),
                    predicates: Some(vec!["urn:secret".into()]),
                    classes: None,
                    subclasses: false,
                    graphs: None,
                    pattern: None,
                    prefixes: Default::default(),
                    hide_inferences: false,
                }),
                read: Access::none(),
                write: Access::none(),
            }],
            caller: Caller::default(),
            limits: Limits::default(),
        },
    );
    let m = view.masked(&s.snapshot()).unwrap();
    assert!(m.mask.is_some());
    m
}

// ------------------------------------------------------------------- RDFS schemas ------

#[test]
fn rdfs_schema_is_reused_across_writes_outside_its_graph_and_predicates() {
    let s = store();
    run(
        &s,
        &format!(
            "INSERT DATA {{ GRAPH <urn:schema> {{ <urn:A> <{SUB}> <urn:B> . <urn:A> <urn:label> \"a\" }} }}"
        ),
    );
    let r = RdfsOnRead::new(SchemaSource::Graph(Some("urn:schema".into())));
    let first = r.schema(&s.snapshot()).unwrap();
    assert_eq!(r.builds(), 1);
    for i in 0..8 {
        // a schema predicate in another graph
        run(
            &s,
            &format!("INSERT DATA {{ GRAPH <urn:data> {{ <urn:x{i}> <{SUB}> <urn:y{i}> }} }}"),
        );
        // another predicate in the schema graph, with a new subject
        run(
            &s,
            &format!("INSERT DATA {{ GRAPH <urn:schema> {{ <urn:n{i}> <urn:label> \"l{i}\" }} }}"),
        );
        let again = r.schema(&s.snapshot()).unwrap();
        assert!(Arc::ptr_eq(&first, &again), "write {i} rebuilt the schema");
        assert_eq!(r.builds(), 1);
    }
    // a dependency changes: the next read sees it
    run(
        &s,
        &format!("INSERT DATA {{ GRAPH <urn:schema> {{ <urn:B> <{SUB}> <urn:C> }} }}"),
    );
    let snap = s.snapshot();
    let changed = r.schema(&snap).unwrap();
    assert_eq!(r.builds(), 2);
    assert_eq!(
        *changed,
        schema_of_graph(&snap, Some("urn:schema")).unwrap()
    );
    assert_ne!(*changed, *first);
    // and so does removing it
    run(
        &s,
        &format!("DELETE DATA {{ GRAPH <urn:schema> {{ <urn:B> <{SUB}> <urn:C> }} }}"),
    );
    let removed = r.schema(&s.snapshot()).unwrap();
    assert_eq!(r.builds(), 3);
    assert_eq!(*removed, *first);
}

#[test]
fn rdfs_schema_sees_a_graph_and_a_predicate_interned_after_it_was_read() {
    let s = store();
    run(&s, "INSERT DATA { <urn:a> <urn:p> <urn:b> }");
    let r = RdfsOnRead::new(SchemaSource::Graph(Some("urn:schema".into())));
    assert!(r.schema(&s.snapshot()).unwrap().is_empty());
    run(
        &s,
        "INSERT DATA { GRAPH <urn:data> { <urn:c> <urn:p> <urn:d> } }",
    );
    assert!(r.schema(&s.snapshot()).unwrap().is_empty());
    assert_eq!(r.builds(), 1);
    // the schema graph and the predicate did not exist when the schema was read
    run(
        &s,
        &format!("INSERT DATA {{ GRAPH <urn:schema> {{ <urn:A> <{SUB}> <urn:B> }} }}"),
    );
    let snap = s.snapshot();
    let schema = r.schema(&snap).unwrap();
    assert!(!schema.is_empty());
    assert_eq!(*schema, schema_of_graph(&snap, Some("urn:schema")).unwrap());
    // a schema predicate first used now, in the schema graph
    run(
        &s,
        &format!("INSERT DATA {{ GRAPH <urn:schema> {{ <urn:p> <{RANGE}> <urn:B> }} }}"),
    );
    let snap = s.snapshot();
    let schema = r.schema(&snap).unwrap();
    assert_eq!(*schema, schema_of_graph(&snap, Some("urn:schema")).unwrap());
    assert_eq!(r.builds(), 3);
}

#[test]
fn rdfs_schema_is_not_reused_for_masked_historical_or_transaction_views() {
    let s = store();
    run(
        &s,
        &format!("INSERT DATA {{ <urn:A> <{SUB}> <urn:B> . <urn:A> <urn:secret> <urn:B> }}"),
    );
    let r = RdfsOnRead::new(SchemaSource::Graph(None));
    let plain = r.schema(&s.snapshot()).unwrap();
    assert_eq!(r.builds(), 1);
    // a view that hides triples reads its own schema
    r.schema(&masked(&s)).unwrap();
    assert_eq!(r.builds(), 2);
    // the plain state is still answered without a rebuild
    assert!(Arc::ptr_eq(&plain, &r.schema(&s.snapshot()).unwrap()));
    assert_eq!(r.builds(), 2);
    // a past state of another commit is not proven against the anchor
    run(
        &s,
        "INSERT DATA { GRAPH <urn:g> { <urn:x> <urn:p> <urn:y> } }",
    );
    let mut past = (*s.snapshot()).clone();
    past.historical = true;
    assert!(!cache::plain(&past));
    r.schema(&past).unwrap();
    assert_eq!(r.builds(), 3);
    // an uncommitted transaction keeps the committed version, and must not read or leave
    // a cached schema
    let mut w = s.write();
    let c = w
        .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:C")))
        .unwrap();
    let b = w
        .intern(&Term::NamedNode(NamedNode::new_unchecked("urn:B")))
        .unwrap();
    let sub = w
        .intern(&Term::NamedNode(NamedNode::new_unchecked(SUB)))
        .unwrap();
    w.insert([b, sub, c, Id::DEFAULT_GRAPH]).unwrap();
    let view = w.view();
    assert!(!view.cacheable);
    let uncommitted = r.schema(&view).unwrap();
    assert_eq!(*uncommitted, schema_of_graph(&view, None).unwrap());
    assert_ne!(*uncommitted, *plain);
    drop(w);
    let after = r.schema(&s.snapshot()).unwrap();
    assert_eq!(*after, *plain);
}

#[test]
fn concurrent_readers_of_a_new_state_build_its_schema_once() {
    let s = store();
    let mut rows = String::new();
    for i in 0..300 {
        rows.push_str(&format!("<urn:c{i}> <{SUB}> <urn:c{}> . ", i + 1));
    }
    run(&s, &format!("INSERT DATA {{ {rows} }}"));
    let r = Arc::new(RdfsOnRead::new(SchemaSource::Graph(None)));
    let snap = s.snapshot();
    let schemas: Vec<_> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let r = r.clone();
                let snap = snap.clone();
                scope.spawn(move || r.schema(&snap).unwrap())
            })
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    assert_eq!(r.builds(), 1);
    assert!(schemas.iter().all(|x| Arc::ptr_eq(x, &schemas[0])));
}

/// A reader that misses, then pauses while another reader of the same state builds and
/// publishes its schema, takes that schema when it finds no build in progress instead of
/// building again.
#[test]
fn a_reader_that_misses_before_a_build_finishes_takes_its_schema() {
    use crate::sparql::rdfs::MISS_HOOK;
    let s = store();
    run(
        &s,
        &format!("INSERT DATA {{ <urn:A> <{SUB}> <urn:B> . <urn:B> <{SUB}> <urn:C> }}"),
    );
    let r = Arc::new(RdfsOnRead::new(SchemaSource::Graph(None)));
    let snap = s.snapshot();
    let inner = Arc::new(parking_lot::Mutex::new(None));
    {
        let (r, snap, inner) = (r.clone(), snap.clone(), inner.clone());
        MISS_HOOK.with(|h| {
            h.set(Some(Box::new(move || {
                *inner.lock() = Some(r.schema(&snap).unwrap());
            })))
        });
    }
    let outer = r.schema(&snap).unwrap();
    let inner = inner.lock().take().expect("the hook ran");
    assert_eq!(r.builds(), 1, "the paused reader built the schema again");
    assert!(Arc::ptr_eq(&outer, &inner));
    assert_eq!(r.building(), 0);
    assert_eq!(*outer, schema_of_graph(&snap, None).unwrap());
}

#[test]
fn rdfs_builds_wait_only_for_a_build_of_their_own_state() {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    let s = store();
    run(&s, &format!("INSERT DATA {{ <urn:A> <{SUB}> <urn:B> }}"));
    // a state that the anchor of a later state cannot answer: its historical view
    let mut old = (*s.snapshot()).clone();
    old.historical = true;
    let old = Arc::new(old);
    run(&s, &format!("INSERT DATA {{ <urn:B> <{SUB}> <urn:C> }}"));
    let live = s.snapshot();
    let r = RdfsOnRead::new(SchemaSource::Graph(None));
    let release = AtomicBool::new(false);
    let waits = AtomicUsize::new(0);
    let deadline = Instant::now() + Duration::from_secs(30);
    std::thread::scope(|scope| {
        // a slow build of the old state, held inside its build until released
        let slow = scope.spawn(|| {
            r.schema_controlled(&old, &mut || {
                while r.building() > 0 && !release.load(Ordering::SeqCst) {
                    assert!(Instant::now() < deadline, "never released");
                    std::thread::sleep(Duration::from_millis(1));
                }
                Ok(())
            })
            .unwrap()
        });
        while r.building() == 0 {
            assert!(Instant::now() < deadline, "the slow build never started");
            std::thread::sleep(Duration::from_millis(1));
        }
        // a reader of the same state waits for that build, polling its own controls
        let waiter = scope.spawn(|| {
            r.schema_controlled(&old, &mut || {
                waits.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
            .unwrap()
        });
        // and one whose request is cancelled while it waits gets its own error
        let mut polls = 0;
        let err = r
            .schema_controlled(&old, &mut || {
                polls += 1;
                if polls == 5 {
                    return Err(crate::error::Error::invalid("waiter cancelled"));
                }
                Ok(())
            })
            .unwrap_err();
        assert!(
            matches!(&err, crate::error::Error::Invalid(m) if m.contains("waiter cancelled")),
            "{err}"
        );
        // a reader of another state builds its own schema meanwhile
        let schema = r.schema(&live).unwrap();
        assert_eq!(*schema, schema_of_graph(&live, None).unwrap());
        assert!(!release.load(Ordering::SeqCst));
        assert_eq!(r.builds(), 2);
        while waits.load(Ordering::SeqCst) < 3 {
            assert!(Instant::now() < deadline, "the waiter never waited");
            std::thread::sleep(Duration::from_millis(1));
        }
        release.store(true, Ordering::SeqCst);
        let built = slow.join().unwrap();
        // the waiter receives that build's schema, though the live build came after it
        let waited = waiter.join().unwrap();
        assert!(Arc::ptr_eq(&built, &waited));
        assert_eq!(*built, schema_of_graph(&old, None).unwrap());
        assert_ne!(*built, *schema);
    });
    assert_eq!(r.builds(), 2);
    assert_eq!(r.building(), 0);
}

// ------------------------------------------------------------- the proof itself ------

fn footprint(p: Id, g: Id) -> Footprint {
    let mut fp = Footprint::default();
    assert!(
        fp.push(Atom::new([None, Some(p.0), None, None], Graphs::Set(Arc::from([g.0]))).unwrap())
    );
    fp
}

#[test]
fn proof_walks_only_the_graphs_it_reads_and_gives_up_past_its_bound() {
    let s = store();
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:s> <urn:p> <urn:o> } GRAPH <urn:B> { <urn:s> <urn:q> <urn:o> } }",
    );
    let snap = s.snapshot();
    let (p, a) = (
        snap.lookup_iri("urn:p").unwrap(),
        snap.lookup_iri("urn:A").unwrap(),
    );
    let fp = footprint(p, a);
    let pin = Pin::of(&snap).unwrap();
    // many writes to another graph: the walk does not visit them
    let rows: String = (0..2 * PROOF_MAX_QUADS)
        .map(|i| format!("<urn:s{i}> <urn:q> <urn:o{i}> . "))
        .collect();
    run(&s, &format!("INSERT DATA {{ GRAPH <urn:B> {{ {rows} }} }}"));
    assert!(cache::unchanged(&pin, &s.snapshot(), &fp, &mut || Ok(())).unwrap());
    // more unrelated changes in the graph read than the bound: no proof
    run(&s, &format!("INSERT DATA {{ GRAPH <urn:A> {{ {rows} }} }}"));
    assert!(!cache::unchanged(&pin, &s.snapshot(), &fp, &mut || Ok(())).unwrap());
    // a masked view is never comparable
    assert!(Pin::of(&masked(&s)).is_none());
    assert!(!cache::unchanged(&pin, &masked(&s), &fp, &mut || Ok(())).unwrap());
}

/// A store with `<urn:s> <urn:p> <urn:o>` in graph A, a pin of that state, the footprint
/// of `urn:p` in A, and then `n` quads of another predicate in A, which the walk of the
/// graph visits and none of which can change the footprint.
fn walked(n: usize) -> (Store, Pin, Footprint) {
    let s = store();
    // `urn:q` is known before the pin, so its quads cannot stand for `urn:p`
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:s> <urn:p> <urn:o> } GRAPH <urn:B> { <urn:s> <urn:q> <urn:o> } }",
    );
    let snap = s.snapshot();
    let fp = footprint(
        snap.lookup_iri("urn:p").unwrap(),
        snap.lookup_iri("urn:A").unwrap(),
    );
    let pin = Pin::of(&snap).unwrap();
    let rows: String = (0..n)
        .map(|i| format!("<urn:s{i}> <urn:q> <urn:o{i}> . "))
        .collect();
    run(
        &s,
        &format!("INSERT DATA {{ GRAPH <urn:A> {{ <urn:s> <urn:q> <urn:o> . {rows} }} }}"),
    );
    (s, pin, fp)
}

#[test]
fn proof_returns_a_cancellation_from_the_middle_of_its_walk() {
    let (s, pin, fp) = walked(3000);
    let snap = s.snapshot();
    // a whole walk polls the request many times
    let mut polls = 0;
    assert!(
        cache::unchanged(&pin, &snap, &fp, &mut || {
            polls += 1;
            Ok(())
        })
        .unwrap()
    );
    assert!(polls > 16, "the walk polled {polls} times");
    // the request is cancelled after the walk started: its error, not a miss, comes back
    let fail_at = polls / 2;
    let mut n = 0;
    let err = cache::unchanged(&pin, &snap, &fp, &mut || {
        n += 1;
        if n == fail_at {
            return Err(crate::error::Error::invalid("cancelled in the walk"));
        }
        Ok(())
    })
    .unwrap_err();
    assert_eq!(n, fail_at, "the walk polled again after the cancellation");
    assert!(
        matches!(&err, crate::error::Error::Invalid(m) if m.contains("cancelled in the walk")),
        "{err}"
    );
}

#[test]
fn rdfs_schema_returns_a_cancellation_from_the_middle_of_its_proof() {
    let s = store();
    run(
        &s,
        &format!("INSERT DATA {{ GRAPH <urn:schema> {{ <urn:A> <{SUB}> <urn:B> }} }}"),
    );
    let before = s.snapshot();
    let rows: String = (0..3000)
        .map(|i| format!("<urn:n{i}> <urn:label> \"l{i}\" . "))
        .collect();
    run(
        &s,
        &format!("INSERT DATA {{ GRAPH <urn:schema> {{ {rows} }} }}"),
    );
    let after = s.snapshot();
    // how often a reuse of the schema polls the request
    let probe = RdfsOnRead::new(SchemaSource::Graph(Some("urn:schema".into())));
    probe.schema(&before).unwrap();
    let mut polls = 0;
    probe
        .schema_controlled(&after, &mut || {
            polls += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(probe.builds(), 1);
    assert!(polls > 16, "the reuse polled {polls} times");
    let r = RdfsOnRead::new(SchemaSource::Graph(Some("urn:schema".into())));
    let first = r.schema(&before).unwrap();
    let fail_at = polls / 2;
    let mut n = 0;
    let err = r
        .schema_controlled(&after, &mut || {
            n += 1;
            if n == fail_at {
                return Err(crate::error::Error::invalid("cancelled in the proof"));
            }
            Ok(())
        })
        .unwrap_err();
    assert_eq!(n, fail_at);
    assert!(
        matches!(&err, crate::error::Error::Invalid(m) if m.contains("cancelled in the proof")),
        "{err}"
    );
    // the cancellation neither built a schema nor left a build behind, and the next
    // reader reuses the anchor
    assert_eq!(r.builds(), 1);
    assert_eq!(r.building(), 0);
    assert!(Arc::ptr_eq(&first, &r.schema(&after).unwrap()));
    assert_eq!(r.builds(), 1);
}

#[test]
fn proof_walks_only_the_graphs_in_scope() {
    let s = store();
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:s> <urn:p> <urn:o> } <urn:s> <urn:p> <urn:o> }",
    );
    let snap = s.snapshot();
    let p = snap.lookup_iri("urn:p").unwrap();
    let atom = |graphs| {
        let mut fp = Footprint::default();
        assert!(fp.push(Atom::new([None, Some(p.0), None, None], graphs).unwrap()));
        fp
    };
    let (named, default) = (atom(Graphs::Named), atom(Graphs::Default));
    let pin = Pin::of(&snap).unwrap();
    // more changed quads of the predicate in the default graph than the bound: a read of
    // the named graphs does not walk them
    let rows: String = (0..2 * PROOF_MAX_QUADS)
        .map(|i| format!("<urn:d{i}> <urn:p> <urn:o{i}> . "))
        .collect();
    run(&s, &format!("INSERT DATA {{ {rows} }}"));
    assert!(cache::unchanged(&pin, &s.snapshot(), &named, &mut || Ok(())).unwrap());
    assert!(!cache::unchanged(&pin, &s.snapshot(), &default, &mut || Ok(())).unwrap());
    // as many in a graph first used now: a read of the default graph does not walk it
    let pin = Pin::of(&s.snapshot()).unwrap();
    run(
        &s,
        &format!("INSERT DATA {{ GRAPH <urn:New> {{ {rows} }} }}"),
    );
    assert!(cache::unchanged(&pin, &s.snapshot(), &default, &mut || Ok(())).unwrap());
    assert!(!cache::unchanged(&pin, &s.snapshot(), &named, &mut || Ok(())).unwrap());
}

#[test]
fn proof_treats_a_freshly_interned_term_as_any_constant() {
    let s = store();
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:s> <urn:p> <urn:o> } }",
    );
    let snap = s.snapshot();
    let (p, a) = (
        snap.lookup_iri("urn:p").unwrap(),
        snap.lookup_iri("urn:A").unwrap(),
    );
    let fp = footprint(p, a);
    let pin = Pin::of(&snap).unwrap();
    // a predicate first used now in the graph read
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:s> <urn:new> <urn:o> } }",
    );
    assert!(!cache::unchanged(&pin, &s.snapshot(), &fp, &mut || Ok(())).unwrap());
    // a graph first used now with the predicate read
    let pin = Pin::of(&s.snapshot()).unwrap();
    run(
        &s,
        "INSERT DATA { GRAPH <urn:Z> { <urn:s> <urn:p> <urn:o> } }",
    );
    assert!(!cache::unchanged(&pin, &s.snapshot(), &fp, &mut || Ok(())).unwrap());
    // once known, neither matters any more
    let pin = Pin::of(&s.snapshot()).unwrap();
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:t> <urn:new> <urn:o> } GRAPH <urn:Z> { <urn:t> <urn:p> <urn:o> } }",
    );
    assert!(cache::unchanged(&pin, &s.snapshot(), &fp, &mut || Ok(())).unwrap());
}

// ------------------------------------------------------------ query result cache ------

const COUNT_A: &str =
    "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:A> { ?s <urn:p> ?o . ?o <urn:q> ?z } }";

fn cached(p: &PlanInfo) -> bool {
    p.cached || p.children.iter().any(cached)
}

fn rows(s: &Store, text: &str, no_cache: bool) -> (Vec<Vec<Option<Term>>>, bool) {
    let r = query(
        s.snapshot(),
        text,
        &QueryOptions {
            no_cache,
            ..Default::default()
        },
    )
    .unwrap();
    (r.test_application_rows(), cached(r.plan()))
}

fn fixture() -> Store {
    let s = store();
    let mut data = String::new();
    for i in 0..50 {
        data.push_str(&format!(
            "<urn:s{i}> <urn:p> <urn:o{i}> . <urn:o{i}> <urn:q> <urn:z{i}> . "
        ));
    }
    // `urn:r` is known before results are cached: a term interned later matches any
    // constant of a cached subtree once (see `proof_treats_a_freshly_interned_term_...`)
    run(
        &s,
        &format!(
            "INSERT DATA {{ GRAPH <urn:A> {{ {data} }} GRAPH <urn:B> {{ {data} <urn:x> <urn:r> <urn:y> }} }}"
        ),
    );
    s
}

#[test]
fn query_results_are_reused_across_writes_to_other_graphs_and_predicates() {
    let s = fixture();
    let (first, hit) = rows(&s, COUNT_A, false);
    assert!(!hit);
    let hits = s.result_cache().hits();
    for i in 0..5 {
        run(
            &s,
            &format!("INSERT DATA {{ GRAPH <urn:B> {{ <urn:b{i}> <urn:p> <urn:o0> }} }}"),
        );
        run(
            &s,
            &format!("INSERT DATA {{ GRAPH <urn:A> {{ <urn:b{i}> <urn:r> <urn:o0> }} }}"),
        );
        let (again, hit) = rows(&s, COUNT_A, false);
        assert!(hit, "write {i} invalidated a result it cannot change");
        assert_eq!(again, first);
        assert_eq!(again, rows(&s, COUNT_A, true).0);
    }
    assert!(s.result_cache().hits() > hits);
    // a dependency changes: the next read recomputes
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:new> <urn:p> <urn:o1> } }",
    );
    let (changed, hit) = rows(&s, COUNT_A, false);
    assert!(!hit);
    assert_ne!(changed, first);
    assert_eq!(changed, rows(&s, COUNT_A, true).0);
    // and the new result is reused in turn
    run(
        &s,
        "INSERT DATA { GRAPH <urn:B> { <urn:c> <urn:q> <urn:d> } }",
    );
    let (again, hit) = rows(&s, COUNT_A, false);
    assert!(hit);
    assert_eq!(again, changed);
    // a deletion of a dependency also invalidates
    run(
        &s,
        "DELETE DATA { GRAPH <urn:A> { <urn:o3> <urn:q> <urn:z3> } }",
    );
    let (deleted, hit) = rows(&s, COUNT_A, false);
    assert!(!hit);
    assert_eq!(deleted, rows(&s, COUNT_A, true).0);
}

#[test]
fn named_graph_results_are_reused_across_large_default_graph_writes() {
    let s = fixture();
    let text = "SELECT (COUNT(*) AS ?n) WHERE { GRAPH ?g { ?s <urn:p> ?o . ?o <urn:q> ?z } }";
    let (first, hit) = rows(&s, text, false);
    assert!(!hit);
    // more changed quads of the read predicates than the proof's bound, all in the default
    // graph, which a read of the named graphs cannot see
    let data: String = (0..PROOF_MAX_QUADS + 100)
        .map(|i| format!("<urn:d{i}> <urn:p> <urn:o{i}> . <urn:o{i}> <urn:q> <urn:z{i}> . "))
        .collect();
    run(&s, &format!("INSERT DATA {{ {data} }}"));
    let (again, hit) = rows(&s, text, false);
    assert!(
        hit,
        "default-graph writes invalidated a read of the named graphs"
    );
    assert_eq!(again, first);
    assert_eq!(again, rows(&s, text, true).0);
}

#[test]
fn query_results_follow_terms_interned_after_they_were_cached() {
    let s = fixture();
    // `urn:late` does not exist yet
    let text = "SELECT ?s ?w WHERE { GRAPH <urn:A> { ?s <urn:p> ?o . ?o <urn:q> ?z OPTIONAL { ?z <urn:late> ?w } } }";
    rows(&s, text, false);
    run(
        &s,
        "INSERT DATA { GRAPH <urn:B> { <urn:z1> <urn:late> 1 } }",
    );
    let (got, _) = rows(&s, text, false);
    assert_eq!(got, rows(&s, text, true).0);
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:z1> <urn:late> 2 } }",
    );
    let (got, _) = rows(&s, text, false);
    assert_eq!(got, rows(&s, text, true).0);
    assert!(
        got.iter()
            .any(|r| r.iter().flatten().any(|t| t.to_string().contains('2')))
    );
    // a graph that did not exist when the result was cached
    let text = "SELECT (COUNT(*) AS ?n) WHERE { GRAPH <urn:C> { ?s <urn:p> ?o . ?o <urn:q> ?z } }";
    rows(&s, text, false);
    run(
        &s,
        "INSERT DATA { GRAPH <urn:C> { <urn:s> <urn:p> <urn:o> . <urn:o> <urn:q> <urn:z> } }",
    );
    let (got, hit) = rows(&s, text, false);
    assert!(!hit);
    assert_eq!(got, rows(&s, text, true).0);
}

#[test]
fn query_results_are_not_reused_for_masked_or_historical_views() {
    let s = fixture();
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:o0> <urn:secret> <urn:z0> } }",
    );
    let text = "SELECT ?s ?o WHERE { GRAPH <urn:A> { ?s <urn:p> ?o . ?o <urn:secret> ?z } }";
    rows(&s, text, false);
    run(
        &s,
        "INSERT DATA { GRAPH <urn:B> { <urn:x> <urn:p> <urn:y> } }",
    );
    let m = masked(&s);
    let r = query(m.clone(), text, &QueryOptions::default()).unwrap();
    assert!(!cached(r.plan()));
    assert!(r.test_application_rows().is_empty());
    let mut past = (*s.snapshot()).clone();
    past.historical = true;
    let r = query(Arc::new(past), text, &QueryOptions::default()).unwrap();
    assert!(!cached(r.plan()));
}

// ------------------------------------------------------- algorithm projections ------

fn edges_read(s: &Store, text: &str) -> (usize, Vec<Vec<Option<Term>>>) {
    edges_read_at(s.snapshot(), text)
}

/// The edges and classes a query of `snap` read while it built projections, and its
/// rows.
fn edges_read_at(snap: Arc<Snapshot>, text: &str) -> (usize, Vec<Vec<Option<Term>>>) {
    use crate::algo::memory;
    use std::cell::Cell;
    use std::rc::Rc;
    let read = Rc::new(Cell::new(0usize));
    let r = read.clone();
    let hook = memory::probe::install(
        move |point| {
            if let memory::probe::Point::Work("projection-edge" | "projection-class", _) = point {
                r.set(r.get() + 1);
            }
        },
        None,
    );
    let result = query(snap, text, &QueryOptions::default());
    drop(hook);
    let result = result.unwrap_or_else(|e| panic!("{text}: {e}"));
    let mut rows = result.test_application_rows();
    rows.sort_by_key(|r| format!("{r:?}"));
    (read.get(), rows)
}

fn fresh_rows(s: &Store, text: &str) -> Vec<Vec<Option<Term>>> {
    let r = query(
        s.snapshot(),
        text,
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
    )
    .unwrap();
    let mut rows = r.test_application_rows();
    rows.sort_by_key(|r| format!("{r:?}"));
    rows
}

const WCC: &str = "PREFIX algo:<urn:x-sparkles:algo#> SELECT ?n ?c WHERE { GRAPH <urn:A> { SERVICE algo:wcc { [] algo:predicate <urn:p> ; algo:concurrency 1 ; algo:node ?n ; algo:component ?c } } }";

#[test]
fn projections_are_reused_across_writes_to_other_graphs_and_predicates() {
    if !alone("projections_are_reused_across_writes_to_other_graphs_and_predicates") {
        return;
    }
    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for i in 0..40 {
        data.push_str(&format!("<urn:n{i}> <urn:p> <urn:n{}> . ", i + 1));
    }
    run(
        &s,
        &format!(
            "INSERT DATA {{ GRAPH <urn:A> {{ {data} }} GRAPH <urn:B> {{ {data} <urn:x> <urn:other> <urn:y> }} }}"
        ),
    );
    let (read, first) = edges_read(&s, WCC);
    assert!(read > 0);
    for i in 0..5 {
        run(
            &s,
            &format!("INSERT DATA {{ GRAPH <urn:B> {{ <urn:m{i}> <urn:p> <urn:n0> }} }}"),
        );
        run(
            &s,
            &format!("INSERT DATA {{ GRAPH <urn:A> {{ <urn:m{i}> <urn:other> <urn:n0> }} }}"),
        );
        let (read, again) = edges_read(&s, WCC);
        assert_eq!(read, 0, "write {i} rebuilt the projection");
        assert_eq!(again, first);
        assert_eq!(again, fresh_rows(&s, WCC));
    }
    // an edge of the projection changes: it is rebuilt
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:x> <urn:p> <urn:y> } }",
    );
    let (read, changed) = edges_read(&s, WCC);
    assert!(read > 0);
    assert_ne!(changed, first);
    assert_eq!(changed, fresh_rows(&s, WCC));
}

#[test]
fn projections_follow_class_and_weight_dependencies() {
    if !alone("projections_follow_class_and_weight_dependencies") {
        return;
    }
    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::new();
    for i in 0..20 {
        data.push_str(&format!(
            "<urn:n{i}> <urn:p> <urn:n{}> . <urn:n{i}> a <urn:K> . ",
            i + 1
        ));
    }
    run(
        &s,
        &format!(
            "INSERT DATA {{ GRAPH <urn:A> {{ {data} }} GRAPH <urn:B> {{ <urn:x> a <urn:Other> }} }}"
        ),
    );
    let text = "PREFIX algo:<urn:x-sparkles:algo#> SELECT ?n ?c WHERE { GRAPH <urn:A> { SERVICE algo:wcc { [] algo:predicate <urn:p> ; algo:nodeClass <urn:K> ; algo:concurrency 1 ; algo:node ?n ; algo:component ?c } } }";
    let (read, first) = edges_read(&s, text);
    assert!(read > 0);
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:x> a <urn:Other> } }",
    );
    assert_eq!(edges_read(&s, text).0, 0);
    // a node gains the class: the projection changes
    run(&s, "INSERT DATA { GRAPH <urn:A> { <urn:n20> a <urn:K> } }");
    let (read, changed) = edges_read(&s, text);
    assert!(read > 0);
    assert_ne!(changed, first);
    assert_eq!(changed, fresh_rows(&s, text));
    // a weighted projection reads its weights through reifiers
    let text = "PREFIX algo:<urn:x-sparkles:algo#> SELECT ?n ?d WHERE { GRAPH <urn:A> { SERVICE algo:sssp { [] algo:source <urn:n0> ; algo:predicate <urn:p> ; algo:weight <urn:w> ; algo:concurrency 1 ; algo:node ?n ; algo:distance ?d } } }";
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:n0> <urn:p> <urn:n1> {| <urn:w> 5 |} } GRAPH <urn:B> { <urn:q> <urn:w> 7 } }",
    );
    let (read, first) = edges_read(&s, text);
    assert!(read > 0);
    assert_eq!(first, fresh_rows(&s, text));
    run(&s, "INSERT DATA { GRAPH <urn:B> { <urn:q> <urn:w> 1 } }");
    assert_eq!(edges_read(&s, text).0, 0);
    run(
        &s,
        "DELETE { GRAPH <urn:A> { ?r <urn:w> 5 } } WHERE { GRAPH <urn:A> { ?r <urn:w> 5 } }",
    );
    let (read, changed) = edges_read(&s, text);
    assert!(read > 0);
    assert_ne!(changed, first);
    assert_eq!(changed, fresh_rows(&s, text));
}

#[test]
fn projections_follow_a_reifier_link_alone() {
    let s = Store::in_memory(StoreOptions::default());
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:n0> <urn:p> <urn:n1> {| <urn:w> 5 |} . <urn:n1> <urn:p> <urn:n2> } }",
    );
    let text = "PREFIX algo:<urn:x-sparkles:algo#> SELECT ?n ?d WHERE { GRAPH <urn:A> { SERVICE algo:sssp { [] algo:source <urn:n0> ; algo:predicate <urn:p> ; algo:weight <urn:w> ; algo:concurrency 1 ; algo:node ?n ; algo:distance ?d } } }";
    let (read, first) = edges_read(&s, text);
    assert!(read > 0);
    assert_eq!(first, fresh_rows(&s, text));
    assert_eq!(edges_read(&s, text).0, 0);
    // the reifier no longer reifies the edge; the edge and the weight quad stay
    run(
        &s,
        "DELETE WHERE { GRAPH <urn:A> { ?r <http://www.w3.org/1999/02/22-rdf-syntax-ns#reifies> ?t } }",
    );
    let count = |q: &str| rows(&s, q, true).0.len();
    assert_eq!(
        count("SELECT * WHERE { GRAPH <urn:A> { <urn:n0> <urn:p> <urn:n1> } }"),
        1
    );
    assert_eq!(
        count("SELECT ?r WHERE { GRAPH <urn:A> { ?r <urn:w> 5 } }"),
        1
    );
    let (read, changed) = edges_read(&s, text);
    assert!(
        read > 0,
        "a removed reifier link reused the weighted projection"
    );
    assert_ne!(changed, first);
    assert_eq!(changed, fresh_rows(&s, text));
}

#[test]
fn projections_are_not_reused_for_masked_or_historical_views() {
    let s = Store::in_memory(StoreOptions::default());
    run(
        &s,
        "INSERT DATA { GRAPH <urn:A> { <urn:a> <urn:p> <urn:b> . <urn:b> <urn:p> <urn:c> . <urn:a> <urn:secret> <urn:c> } }",
    );
    edges_read(&s, WCC);
    run(
        &s,
        "INSERT DATA { GRAPH <urn:B> { <urn:x> <urn:p> <urn:y> } }",
    );
    let probe = |snap: Arc<Snapshot>| {
        use crate::algo::memory;
        use std::cell::Cell;
        use std::rc::Rc;
        let read = Rc::new(Cell::new(0usize));
        let r = read.clone();
        let hook = memory::probe::install(
            move |point| {
                if let memory::probe::Point::Work("projection-edge", _) = point {
                    r.set(r.get() + 1);
                }
            },
            None,
        );
        query(snap, WCC, &QueryOptions::default()).unwrap();
        drop(hook);
        read.get()
    };
    assert!(probe(masked(&s)) > 0);
    let mut past = (*s.snapshot()).clone();
    past.historical = true;
    assert!(probe(Arc::new(past)) > 0);
}

/// The peak memory of the algorithm call of a query of `s`.
fn algo_peak(s: &Store, text: &str) -> u64 {
    fn walk(p: &PlanInfo) -> Option<u64> {
        if p.operator == "AlgoCall" {
            return p.counters.as_ref()?.get("peakBytes")?.as_u64();
        }
        p.children.iter().find_map(walk)
    }
    let r = query(s.snapshot(), text, &QueryOptions::default()).unwrap();
    walk(r.plan()).expect("an algorithm call")
}

/// A reuse proof whose scratch the call's memory limit cannot admit is a miss: the call
/// builds the projection within the limit instead of failing.
#[test]
fn projection_reuse_past_the_memory_limit_builds_instead() {
    if !alone("projection_reuse_past_the_memory_limit_builds_instead") {
        return;
    }
    // every term the later writes use is known before the projection is cached, so a
    // write to graph B alone proves
    let load = |s: &Store| {
        run(
            s,
            "INSERT DATA { GRAPH <urn:A> { <urn:a> <urn:pm> <urn:b> . <urn:b> <urn:pm> <urn:c> } GRAPH <urn:B> { <urn:x> <urn:q> <urn:y> } }",
        )
    };
    let text = |limit: Option<u64>| {
        let limit = limit.map_or(String::new(), |l| format!("algo:maxMemory {l} ;"));
        format!(
            "PREFIX algo:<urn:x-sparkles:algo#> SELECT ?n ?c WHERE {{ GRAPH <urn:A> {{ SERVICE algo:wcc {{ [] algo:predicate <urn:pm> ; algo:concurrency 1 ; {limit} algo:node ?n ; algo:component ?c }} }} }}"
        )
    };
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    // the cold build's peak, which leaves an anchor
    let cold = algo_peak(&s, &text(None));
    let expected = fresh_rows(&s, &text(None));
    // a store of the same data has no anchor, and its cold build fits the limit
    let twin = Store::in_memory(StoreOptions::default());
    load(&twin);
    let (read, got) = edges_read(&twin, &text(Some(cold)));
    assert!(read > 0);
    assert_eq!(got, expected);
    // a write to graph B proves without a limit
    run(
        &s,
        "INSERT DATA { GRAPH <urn:B> { <urn:x> <urn:pm> <urn:y> } }",
    );
    let (read, got) = edges_read(&s, &text(None));
    assert_eq!(read, 0);
    assert_eq!(got, expected);
    // after another such write, the warm anchor's proof needs more scratch than the
    // limit admits, so the call builds the projection again within it
    run(
        &s,
        "INSERT DATA { GRAPH <urn:B> { <urn:y> <urn:pm> <urn:x> } }",
    );
    let (read, got) = edges_read(&s, &text(Some(cold)));
    assert!(read > 0, "the projection was reused past its memory limit");
    assert_eq!(got, expected);
    // without the limit an anchor proves and the projection is reused
    run(
        &s,
        "INSERT DATA { GRAPH <urn:B> { <urn:y> <urn:pm> <urn:y> } }",
    );
    let (read, got) = edges_read(&s, &text(None));
    assert_eq!(read, 0);
    assert_eq!(got, expected);
}

// ------------------------------------------------------------- pin lifetimes ------

/// A pin lives only in an entry that a cache admitted: none is kept while the caches are
/// off, and evicting or clearing an entry releases its pin. The check counts every pin of
/// the process and turns the process-wide projection cache off, so it runs in a process
/// of its own.
#[test]
fn pins_live_only_with_admitted_cache_entries() {
    use crate::algo;
    use crate::sparql::algosvc::projection_anchors;
    if !alone("pins_live_only_with_admitted_cache_entries") {
        return;
    }
    let load = |s: &Store| {
        let mut data = String::new();
        for i in 0..50 {
            data.push_str(&format!(
                "<urn:s{i}> <urn:p> <urn:o{i}> . <urn:o{i}> <urn:q> <urn:z{i}> . "
            ));
        }
        run(
            s,
            &format!("INSERT DATA {{ GRAPH <urn:A> {{ {data} }} GRAPH <urn:B> {{ {data} }} }}"),
        );
    };
    assert_eq!(cache::live_pins(), 0);
    // both caches off: no pin and no anchor, however often the values are computed
    algo::cache::set_limit(0);
    let s = Store::in_memory(StoreOptions {
        result_cache_bytes: 0,
        result_cache_min_ms: 0.0,
        ..Default::default()
    });
    load(&s);
    for i in 0..3 {
        rows(&s, COUNT_A, false);
        assert!(edges_read(&s, WCC).0 > 0);
        run(
            &s,
            &format!("INSERT DATA {{ GRAPH <urn:B> {{ <urn:b{i}> <urn:p> <urn:o0> }} }}"),
        );
    }
    assert_eq!(cache::live_pins(), 0);
    assert_eq!(projection_anchors(), 0);
    drop(s);
    // both caches on: each admitted reusable entry holds one pin
    algo::cache::set_limit(256 << 20);
    let s = store();
    load(&s);
    // the state whose entries are computed, and which reuse at later commits answers
    let first = s.snapshot();
    let (first_rows, hit) = rows(&s, COUNT_A, false);
    assert!(!hit);
    let results = cache::live_pins();
    assert!(results > 0);
    assert!(edges_read(&s, WCC).0 > 0);
    let both = cache::live_pins();
    assert!(both > results);
    assert_eq!(projection_anchors(), 1);
    // reuse moves the pins to the new state without adding any
    for i in 0..3 {
        run(
            &s,
            &format!("INSERT DATA {{ GRAPH <urn:B> {{ <urn:c{i}> <urn:p> <urn:o0> }} }}"),
        );
        assert!(rows(&s, COUNT_A, false).1);
        assert_eq!(edges_read(&s, WCC).0, 0);
        assert_eq!(cache::live_pins(), both);
    }
    // a write to a dependency replaces each anchor with one of the new state's entry: the
    // old exact-key entries stay cached for their own state, and the retired anchors
    // revoke their pins, so the pins stay those of the anchors
    let entries = s.result_cache().entries();
    let projections = sparkles_graph::cache::stats().1;
    for i in 0..4 {
        run(
            &s,
            &format!("INSERT DATA {{ GRAPH <urn:A> {{ <urn:x{i}> <urn:p> <urn:o0> }} }}"),
        );
        let (now, _) = rows(&s, COUNT_A, false);
        assert_eq!(now, rows(&s, COUNT_A, true).0);
        assert!(edges_read(&s, WCC).0 > 0);
        assert_eq!(cache::live_pins(), both, "write {i} left a retired pin");
        assert_eq!(projection_anchors(), 1);
    }
    assert!(s.result_cache().entries() > entries);
    assert!(sparkles_graph::cache::stats().1 > projections);
    let r = query(first.clone(), COUNT_A, &QueryOptions::default()).unwrap();
    assert!(cached(r.plan()), "the first state's entry was dropped");
    assert_eq!(r.test_application_rows(), first_rows);
    assert_eq!(edges_read_at(first, WCC).0, 0);
    assert_eq!(cache::live_pins(), both);
    // evicting the projections releases their pins
    algo::cache::set_limit(0);
    assert_eq!(cache::live_pins(), results);
    // and clearing the results releases theirs
    s.result_cache().clear();
    assert_eq!(cache::live_pins(), 0);
    algo::cache::set_limit(256 << 20);
}
