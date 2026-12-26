//! `graph` views (spec F13 §2.3 and §6.1): the commits that keep a view's named graph
//! current, the graph's reservation, and the mark of an undeclassified graph.

use super::graphs;
use super::runtime::{Host, OpenHost, Runtime, RuntimeOptions};
use super::views::{Maintenance, ViewDef, ViewState};
use oxrdf::Term;
use sparkles_core::access::GraphAccess;
use sparkles_core::branch::BranchOptions;
use sparkles_core::commit::CommitKind;
use sparkles_core::sparql::{self, QueryOptions};
use sparkles_core::store::{Store, StoreOptions};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const OUT: &str = "urn:x-sparkles:view:pairs";
const PAIRS: &str = "CONSTRUCT { ?a <urn:with> ?t } WHERE { ?a <urn:in> ?t }";
const THREE: &str = "INSERT DATA { <urn:a> <urn:in> <urn:t1> . <urn:b> <urn:in> <urn:t1> . <urn:c> <urn:in> <urn:t2> }";

/// A host whose policy can start to restrict reads.
#[derive(Default)]
struct Policy {
    restricts: AtomicBool,
    epoch: AtomicU64,
}

impl Policy {
    fn restrict(&self, on: bool) {
        self.restricts.store(on, Ordering::SeqCst);
        self.epoch.fetch_add(1, Ordering::SeqCst);
    }
}

impl Host for Policy {
    fn access(&self, _: Option<&str>) -> sparkles_core::Result<Option<Arc<GraphAccess>>> {
        Ok(None)
    }
    fn stored_query(&self, name: &str) -> sparkles_core::Result<String> {
        OpenHost.stored_query(name)
    }
    fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }
    fn restricts_reads(&self) -> bool {
        self.restricts.load(Ordering::SeqCst)
    }
}

fn open(dir: &std::path::Path) -> Store {
    Store::open(
        dir,
        StoreOptions {
            change_log: true,
            history_max_generations: 8,
            ..Default::default()
        },
    )
    .expect("open")
}

fn runtime(s: &Store, dir: &std::path::Path) -> Arc<Runtime> {
    let rt = Runtime::open(
        Some(dir.to_path_buf()),
        s.dataset_id(),
        RuntimeOptions::default(),
    );
    rt.set_host(Arc::new(OpenHost));
    rt
}

fn try_upd(s: &Store, u: &str) -> sparkles_core::Result<()> {
    sparql::update::update(s, u, &QueryOptions::default()).map(drop)
}

fn upd(s: &Store, u: &str) {
    try_upd(s, u).expect(u);
}

/// The triples of `graph`, sorted.
fn triples(s: &Store, graph: &str) -> Vec<String> {
    let r = sparql::query(
        s.snapshot(),
        &format!("SELECT ?s ?p ?o WHERE {{ GRAPH <{graph}> {{ ?s ?p ?o }} }}"),
        &QueryOptions {
            no_cache: true,
            ..Default::default()
        },
    )
    .expect("triples");
    let mut out: Vec<String> = r
        .test_application_rows()
        .into_iter()
        .map(|row| {
            row.iter()
                .map(|t| t.as_ref().map(Term::to_string).unwrap_or_default())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    out.sort();
    out
}

fn with(rows: &[(&str, &str)]) -> Vec<String> {
    rows.iter()
        .map(|(a, t)| format!("<urn:{a}> <urn:with> <urn:{t}>"))
        .collect()
}

fn suspended(rt: &Runtime, s: &Store, name: &str) -> String {
    match rt.get(s, name).unwrap().state {
        ViewState::Suspended { reason } => reason,
        other => panic!("{name}: {other:?}"),
    }
}

fn marked(s: &Store) -> Vec<String> {
    s.undeclassified_view_graphs()
        .unwrap()
        .iter()
        .map(|g| g.to_string())
        .collect()
}

/// A11: a CONSTRUCT view in `graph` mode writes its three triples in one `view` commit,
/// and an insertion yields a second commit with one triple. The view's own commits do
/// not make it write again, and no other writer changes its graph.
#[test]
fn a11_a_graph_view_commits_its_changes() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    upd(&s, THREE);
    let rt = runtime(&s, dir.path());
    let info = rt.put(&s, "pairs", ViewDef::graph(PAIRS)).unwrap();
    assert_eq!(info.output_graph.as_deref(), Some(OUT));
    assert!(matches!(info.state, ViewState::Building));
    let source = s.head_commit().seq;
    rt.round(&s);
    let first = s.head_commit();
    assert_eq!(first.seq, source + 1);
    assert_eq!(first.kind, CommitKind::View);
    assert_eq!((first.inserted, first.deleted), (3, 0));
    let rows = [("a", "t1"), ("b", "t1"), ("c", "t2")];
    assert_eq!(triples(&s, OUT), with(&rows));

    for _ in 0..3 {
        rt.round(&s);
    }
    assert_eq!(
        s.head_commit().seq,
        first.seq,
        "the view does not follow itself"
    );
    let info = rt.get(&s, "pairs").unwrap();
    assert!(matches!(info.state, ViewState::Current), "{:?}", info.state);
    assert_eq!(info.output_commit, Some(first.seq));

    upd(&s, "INSERT DATA { <urn:d> <urn:in> <urn:t2> }");
    rt.round(&s);
    let second = s.head_commit();
    assert_eq!(second.kind, CommitKind::View);
    assert_eq!((second.inserted, second.deleted), (1, 0));
    upd(&s, "DELETE DATA { <urn:a> <urn:in> <urn:t1> }");
    rt.round(&s);
    let third = s.head_commit();
    assert_eq!((third.inserted, third.deleted), (0, 1));
    let rows = [("b", "t1"), ("c", "t2"), ("d", "t2")];
    assert_eq!(triples(&s, OUT), with(&rows));

    // a commit that the query does not read adds none
    upd(&s, "INSERT DATA { <urn:a> <urn:other> 1 }");
    let head = s.head_commit().seq;
    rt.round(&s);
    assert_eq!(s.head_commit().seq, head);

    for u in [
        format!("INSERT DATA {{ GRAPH <{OUT}> {{ <urn:x> <urn:y> 1 }} }}"),
        format!("DELETE WHERE {{ GRAPH <{OUT}> {{ ?s ?p ?o }} }}"),
        format!("CLEAR GRAPH <{OUT}>"),
        format!("DROP GRAPH <{OUT}>"),
    ] {
        assert_eq!(try_upd(&s, &u).unwrap_err().code(), "view-graph", "{u}");
    }
    assert_eq!(s.head_commit().seq, head);
    assert_eq!(triples(&s, OUT), with(&rows));
    rt.close(&s);
}

/// One commit holds the changes that a round makes for every graph view.
#[test]
fn a_round_writes_every_view_in_one_commit() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    upd(&s, THREE);
    let rt = runtime(&s, dir.path());
    rt.put(&s, "pairs", ViewDef::graph(PAIRS)).unwrap();
    let mut teams = ViewDef::graph("CONSTRUCT { ?t a <urn:Team> } WHERE { ?p <urn:in> ?t }");
    teams.graph = Some("urn:teams".into());
    rt.put(&s, "teams", teams).unwrap();
    let source = s.head_commit().seq;
    rt.round(&s);
    let head = s.head_commit();
    assert_eq!(head.seq, source + 1);
    // the template's triples are distinct, so each team is written once
    assert_eq!((head.inserted, head.deleted), (5, 0));
    assert_eq!(triples(&s, "urn:teams").len(), 2);
    rt.close(&s);
}

/// A restart and a rebuild compare the result with the graph and write only what
/// differs, and the minted nodes keep their names.
#[test]
fn restarts_and_rebuilds_keep_the_graph() {
    let dir = tempfile::tempdir().unwrap();
    let minted = "CONSTRUCT { ?t <urn:has> [ <urn:member> ?p ] } WHERE { ?p <urn:in> ?t }";
    let (before, head) = {
        let s = open(dir.path());
        upd(&s, THREE);
        let rt = runtime(&s, dir.path());
        rt.put(&s, "pairs", ViewDef::graph(minted)).unwrap();
        rt.round(&s);
        let first = s.head_commit();
        assert_eq!((first.kind, first.inserted), (CommitKind::View, 6));
        rt.rebuild("pairs").unwrap();
        rt.round(&s);
        assert_eq!(
            s.head_commit().seq,
            first.seq,
            "a rebuild writes nothing new"
        );
        rt.close(&s);
        (triples(&s, OUT), first.seq)
    };
    let s = open(dir.path());
    let refused = try_upd(
        &s,
        &format!("INSERT DATA {{ GRAPH <{OUT}> {{ <urn:x> <urn:y> 1 }} }}"),
    );
    assert_eq!(
        refused.unwrap_err().code(),
        "view-graph",
        "the graph is reserved before the views start"
    );
    let rt = runtime(&s, dir.path());
    rt.round(&s);
    assert_eq!(s.head_commit().seq, head, "a restart writes nothing new");
    assert_eq!(triples(&s, OUT), before);
    rt.close(&s);
    drop(rt);
    // a change made while no runtime runs is written by the next one
    upd(&s, "DELETE DATA { <urn:a> <urn:in> <urn:t1> }");
    let rt = runtime(&s, dir.path());
    rt.round(&s);
    let head = s.head_commit();
    assert_eq!((head.kind, head.deleted), (CommitKind::View, 2));
    rt.close(&s);
}

/// A deleted view gives its graph up with or without its triples, and the mark of an
/// undeclassified graph stays either way.
#[test]
fn deletion_keeps_the_mark() {
    for drop_graph in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = open(dir.path());
        upd(&s, THREE);
        let rt = runtime(&s, dir.path());
        rt.put(&s, "pairs", ViewDef::graph(PAIRS)).unwrap();
        assert!(marked(&s).is_empty(), "nothing was written");
        rt.round(&s);
        assert_eq!(marked(&s), [OUT]);
        assert_eq!(rt.delete("pairs").unwrap_err().code(), "view-graph");
        rt.remove(&s, "pairs", drop_graph, |_| Ok(())).unwrap();
        assert!(rt.get(&s, "pairs").is_err());
        assert_eq!(triples(&s, OUT).len(), if drop_graph { 0 } else { 3 });
        assert_eq!(marked(&s), [OUT], "dropGraph {drop_graph}");
        let (record, _) = graphs::read(&s).unwrap();
        assert_eq!(record.view_of(OUT), None);
        // the graph is an ordinary one again
        upd(
            &s,
            &format!("INSERT DATA {{ GRAPH <{OUT}> {{ <urn:x> <urn:y> 1 }} }}"),
        );
        // so a view does not take it over with what it holds
        let e = rt.put(&s, "pairs", ViewDef::graph(PAIRS)).unwrap_err();
        assert_eq!(e.code(), "view-graph", "{e}");
        assert!(rt.get(&s, "pairs").is_err());
        upd(&s, &format!("CLEAR GRAPH <{OUT}>"));
        rt.close(&s);
        drop(rt);
        drop(s);
        let s = open(dir.path());
        assert_eq!(marked(&s), [OUT], "the mark is durable");
        let rt = runtime(&s, dir.path());
        assert!(rt.declassify_graph(&s, OUT).unwrap());
        assert!(!rt.declassify_graph(&s, OUT).unwrap());
        assert!(marked(&s).is_empty());
        rt.close(&s);
    }
}

/// What a graph view may not be, each refused before it reserves anything.
#[test]
fn definitions_that_cannot_write_a_graph_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    upd(
        &s,
        "INSERT DATA { GRAPH <urn:full> { <urn:a> <urn:in> 1 } }",
    );
    let rt = runtime(&s, dir.path());
    let named = |g: &str| {
        let mut d = ViewDef::graph(PAIRS);
        d.graph = Some(g.into());
        d
    };
    let mut table = ViewDef::table(PAIRS);
    table.graph = Some("urn:g".into());
    for (def, code) in [
        (
            ViewDef::graph("SELECT ?a WHERE { ?a <urn:in> ?t }"),
            "invalid-view",
        ),
        (table, "invalid-view"),
        (named("urn:full"), "view-graph"),
    ] {
        let e = rt.put(&s, "v", def).unwrap_err();
        assert_eq!(e.code(), code, "{e}");
        assert!(rt.get(&s, "v").is_err());
        let (record, _) = graphs::read(&s).unwrap();
        assert!(record.graphs.is_empty(), "{record:?}");
    }
    rt.put(&s, "one", named("urn:g")).unwrap();
    let e = rt.put(&s, "two", named("urn:g")).unwrap_err();
    assert_eq!(e.code(), "view-graph", "{e}");
    // a view moves to another graph, and back to a table
    rt.put(&s, "one", named("urn:h")).unwrap();
    let (record, _) = graphs::read(&s).unwrap();
    assert_eq!(record.reserved(), ["urn:h"]);
    rt.put(&s, "one", ViewDef::table(PAIRS)).unwrap();
    let (record, _) = graphs::read(&s).unwrap();
    assert!(record.reserved().is_empty());
    rt.close(&s);
}

/// A cancelled first evaluation writes nothing and waits for a rebuild.
#[test]
fn a_cancelled_build_waits_for_a_rebuild() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    upd(&s, THREE);
    let rt = runtime(&s, dir.path());
    let put = || {
        rt.put_build(&s, "pairs", ViewDef::graph(PAIRS), |_| Ok(()))
            .unwrap()
            .1
    };
    let (first, build) = (put(), put());
    assert!(
        !rt.cancel_build("pairs", Some(&first)).unwrap(),
        "the build of a replacement with the same definition goes on"
    );
    assert!(rt.cancel_build("pairs", Some(&build)).unwrap());
    let head = s.head_commit().seq;
    rt.round(&s);
    assert!(suspended(&rt, &s, "pairs").starts_with("cancelled"));
    assert_eq!(s.head_commit().seq, head);
    rt.rebuild("pairs").unwrap();
    rt.round(&s);
    assert_eq!(triples(&s, OUT).len(), 3);
    assert!(
        !rt.cancel_build("pairs", None).unwrap(),
        "nothing is left to cancel"
    );
    // a finished build's token does not stop the rebuild after it
    let done = rt.rebuild_build("pairs", |_| Ok(())).unwrap();
    rt.round(&s);
    let again = rt.rebuild_build("pairs", |_| Ok(())).unwrap();
    for old in [&build, &done] {
        assert!(!rt.cancel_build("pairs", Some(old)).unwrap());
    }
    assert!(matches!(
        rt.get(&s, "pairs").unwrap().state,
        ViewState::Building
    ));
    assert!(rt.cancel_build("pairs", Some(&again)).unwrap());
    rt.close(&s);
}

/// Each evaluation keeps how it ended, whatever the view does afterwards.
#[test]
fn a_build_keeps_its_own_end() {
    use std::time::Duration;
    for def in [ViewDef::graph(PAIRS), ViewDef::table(PAIRS)] {
        let dir = tempfile::tempdir().unwrap();
        let s = open(dir.path());
        upd(&s, THREE);
        let rt = runtime(&s, dir.path());
        let put = || {
            rt.put_build(&s, "pairs", def.clone(), |_| Ok(()))
                .unwrap()
                .1
        };
        let rebuild = || rt.rebuild_build("pairs", |_| Ok(())).unwrap();
        let end = |build| {
            rt.wait_build("pairs", build, Duration::from_secs(5), &|| Ok(()))
                .unwrap()
                .state
        };
        let reason = |build| match end(build) {
            ViewState::Suspended { reason } => reason,
            other => panic!("{other:?}"),
        };
        let replaced = put();
        let built = put();
        rt.round(&s);
        let cancelled = rebuild();
        assert!(rt.cancel_build("pairs", Some(&cancelled)).unwrap());
        let rebuilt = rebuild();
        rt.round(&s);
        let removed = rebuild();
        rt.remove(&s, "pairs", false, |_| Ok(())).unwrap();
        assert!(reason(&replaced).starts_with("superseded"));
        assert_eq!(end(&built), ViewState::Current);
        assert!(reason(&cancelled).starts_with("cancelled"));
        assert_eq!(end(&rebuilt), ViewState::Current);
        assert!(reason(&removed).starts_with("removed"));
        rt.close(&s);
    }
}

/// A view over its budget is suspended and leaves its graph alone.
#[test]
fn a_view_over_its_budget_writes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    upd(&s, THREE);
    let rt = runtime(&s, dir.path());
    let mut def = ViewDef::graph(PAIRS);
    def.memory_bytes = 1;
    rt.put(&s, "pairs", def).unwrap();
    let head = s.head_commit().seq;
    rt.round(&s);
    let reason = suspended(&rt, &s, "pairs");
    assert!(reason.starts_with("over-budget"), "{reason}");
    assert_eq!(s.head_commit().seq, head);
    rt.close(&s);
}

/// Under a policy that restricts reads, a graph view needs `declassify`. Those without
/// it are suspended before the policy applies, whether or not they wrote their graph.
#[test]
fn a_restricting_policy_needs_declassification() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    upd(&s, THREE);
    let rt = runtime(&s, dir.path());
    let policy = Arc::new(Policy::default());
    rt.set_host(policy.clone());
    rt.put(&s, "pairs", ViewDef::graph(PAIRS)).unwrap();
    let mut released = ViewDef::graph(PAIRS);
    released.graph = Some("urn:released".into());
    released.declassify = Some(true);
    rt.put(&s, "released", released.clone()).unwrap();
    rt.round(&s);
    assert_eq!(marked(&s), [OUT], "only the undeclassified graph is marked");
    let mut unwritten = ViewDef::graph(PAIRS);
    unwritten.graph = Some("urn:unwritten".into());
    rt.put(&s, "unwritten", unwritten.clone()).unwrap();

    assert_eq!(rt.suspend_undeclassified(), ["pairs", "unwritten"]);
    policy.restrict(true);
    upd(&s, "INSERT DATA { <urn:d> <urn:in> <urn:t2> }");
    rt.round(&s);
    for name in ["pairs", "unwritten"] {
        let reason = suspended(&rt, &s, name);
        assert!(reason.starts_with("declassify-required"), "{reason}");
    }
    assert_eq!(triples(&s, OUT).len(), 3);
    assert!(triples(&s, "urn:unwritten").is_empty());
    assert_eq!(triples(&s, "urn:released").len(), 4);

    // neither a rebuild nor a new definition gets past the policy
    rt.rebuild("pairs").unwrap();
    rt.round(&s);
    assert_eq!(triples(&s, OUT).len(), 3);
    let e = rt.put(&s, "unwritten", unwritten).unwrap_err();
    assert_eq!(e.code(), "declassify-required", "{e}");
    // the view would mark its graph again
    let e = rt.declassify_graph(&s, OUT).unwrap_err();
    assert_eq!(e.code(), "view-graph", "{e}");

    // a definition that declassifies runs, and an earlier mark waits for its own release
    let mut def = ViewDef::graph(PAIRS);
    def.declassify = Some(true);
    rt.put(&s, "pairs", def).unwrap();
    rt.round(&s);
    assert_eq!(triples(&s, OUT).len(), 4);
    assert_eq!(marked(&s), [OUT]);
    assert!(rt.declassify_graph(&s, OUT).unwrap());
    assert!(marked(&s).is_empty());
    rt.close(&s);
}

/// A policy that starts to restrict reads after a restart suspends the view when it
/// attaches, so its graph is not written.
#[test]
fn a_restart_checks_the_policy_again() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = open(dir.path());
        let rt = runtime(&s, dir.path());
        rt.put(&s, "pairs", ViewDef::graph(PAIRS)).unwrap();
        rt.close(&s);
    }
    let s = open(dir.path());
    upd(&s, THREE);
    let rt = Runtime::open(
        Some(dir.path().to_path_buf()),
        s.dataset_id(),
        RuntimeOptions::default(),
    );
    let policy = Arc::new(Policy::default());
    policy.restrict(true);
    rt.set_host(policy);
    rt.round(&s);
    let reason = suspended(&rt, &s, "pairs");
    assert!(reason.starts_with("declassify-required"), "{reason}");
    assert!(triples(&s, OUT).is_empty());
    assert!(marked(&s).is_empty());
    rt.close(&s);
}

/// A branch keeps the graph that main reserved closed to its own writers, and carries
/// what the graph held when it was made.
#[test]
fn a_branch_shares_the_reservation() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    upd(&s, THREE);
    let rt = runtime(&s, dir.path());
    rt.put(&s, "pairs", ViewDef::graph(PAIRS)).unwrap();
    rt.round(&s);
    s.create_branch("dev", &BranchOptions::default()).unwrap();
    {
        let dev = s.branch("dev").unwrap();
        assert_eq!(triples(&dev, OUT).len(), 3);
        let e = try_upd(&dev, &format!("CLEAR GRAPH <{OUT}>")).unwrap_err();
        assert_eq!(e.code(), "view-graph", "{e}");
        upd(&dev, "INSERT DATA { <urn:d> <urn:in> <urn:t2> }");
        assert_eq!(marked(&dev), [OUT], "the mark covers every branch");
    }
    rt.round(&s);
    assert_eq!(triples(&s, OUT).len(), 3, "main does not see the branch");
    rt.remove(&s, "pairs", true, |_| Ok(())).unwrap();
    assert!(triples(&s, OUT).is_empty());
    assert!(
        triples(&s.branch("dev").unwrap(), OUT).is_empty(),
        "the graph is dropped on every branch"
    );
    rt.close(&s);
}

fn named(graph: &str) -> ViewDef {
    let mut d = ViewDef::graph(PAIRS);
    d.graph = Some(graph.into());
    d
}

/// A cancellation that arrives while a round writes the graph, before or after it applied
/// the changes, keeps the round from committing them.
#[test]
fn a_cancellation_during_the_write_publishes_nothing() {
    for failpoint in ["view-graph-writing", "view-graph-applied"] {
        let dir = tempfile::tempdir().unwrap();
        let s = open(dir.path());
        upd(&s, THREE);
        let rt = runtime(&s, dir.path());
        rt.put(&s, "pairs", ViewDef::graph(PAIRS)).unwrap();
        rt.put(&s, "other", named("urn:other")).unwrap();
        let head = s.head_commit().seq;
        let cancelled = Arc::new(AtomicU64::new(0));
        let (seen, target) = (cancelled.clone(), rt.clone());
        s.set_failpoint(
            failpoint,
            Some(Arc::new(move |_| {
                if target.cancel_build("pairs", None).unwrap() {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
            })),
        );
        rt.round(&s);
        s.set_failpoint(failpoint, None);
        assert_eq!(cancelled.load(Ordering::SeqCst), 1, "{failpoint}");
        assert!(suspended(&rt, &s, "pairs").starts_with("cancelled"));
        assert!(triples(&s, OUT).is_empty(), "{failpoint}");
        // the round's other view is written without it
        assert_eq!(triples(&s, "urn:other").len(), 3, "{failpoint}");
        assert_eq!(s.head_commit().seq, head + 1, "{failpoint}");
        rt.rebuild("pairs").unwrap();
        rt.round(&s);
        assert_eq!(triples(&s, OUT).len(), 3, "{failpoint}");
        rt.close(&s);
    }
}

/// A cancellation that arrives after the commit, before the view shows it, waits for the
/// round and leaves the built view running, also when the mode changes in between.
#[test]
fn a_cancellation_after_the_commit_keeps_the_view() {
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;
    for (mode, named) in [(false, false), (false, true), (true, false), (true, true)] {
        let what = format!("mode change {mode}, cancelled by name {named}");
        let dir = tempfile::tempdir().unwrap();
        let s = open(dir.path());
        upd(&s, THREE);
        let rt = runtime(&s, dir.path());
        let build = rt
            .put_build(&s, "pairs", ViewDef::graph(PAIRS), |_| Ok(()))
            .unwrap()
            .1;
        let seen = Arc::new(Mutex::new(None));
        let (slot, target, token) = (seen.clone(), rt.clone(), build.clone());
        s.set_failpoint(
            "view-graph-committed",
            Some(Arc::new(move |_| {
                if mode {
                    target.mode_changed();
                }
                let (done, answer) = mpsc::channel();
                let (target, token) = (target.clone(), token.clone());
                std::thread::spawn(move || {
                    let build = (!named).then_some(&token);
                    let _ = done.send(target.cancel_build("pairs", build).unwrap());
                });
                let early = answer.recv_timeout(Duration::from_millis(200)).ok();
                *slot.lock().unwrap() = Some((early, answer));
            })),
        );
        rt.round(&s);
        s.set_failpoint("view-graph-committed", None);
        let (early, answer) = seen.lock().unwrap().take().expect("the round committed");
        assert_eq!(early, None, "{what}: the cancellation waits for the round");
        assert!(
            !answer.recv_timeout(Duration::from_secs(30)).unwrap(),
            "{what}"
        );
        let head = s.head_commit().seq;
        let end = rt
            .wait_build("pairs", &build, Duration::from_secs(5), &|| Ok(()))
            .unwrap();
        assert_eq!(end.state, ViewState::Current, "{what}");
        assert_eq!(end.output_commit, Some(head), "{what}");
        let info = rt.get(&s, "pairs").unwrap();
        assert_eq!(info.output_commit, Some(head), "{what}");
        if !mode {
            // the view does not count its own commit until the next round
            assert_eq!(info.state, ViewState::Behind { commits: 1 });
        }
        rt.round(&s);
        assert_eq!(s.head_commit().seq, head, "{what}");
        let info = rt.get(&s, "pairs").unwrap();
        assert_eq!(info.state, ViewState::Current, "{what}");
        assert_eq!(triples(&s, OUT).len(), 3, "{what}");
        rt.close(&s);
    }
}

/// A rebuild that arrives after the commit, before the view shows it, waits for the round,
/// so the committed evaluation keeps its result and the view its output commit.
#[test]
fn a_rebuild_after_the_commit_keeps_the_former_result() {
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;
    for mode in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = open(dir.path());
        upd(&s, THREE);
        let rt = runtime(&s, dir.path());
        let first = rt
            .put_build(&s, "pairs", ViewDef::graph(PAIRS), |_| Ok(()))
            .unwrap()
            .1;
        let seen = Arc::new(Mutex::new(None));
        let (slot, target) = (seen.clone(), rt.clone());
        s.set_failpoint(
            "view-graph-committed",
            Some(Arc::new(move |_| {
                if mode {
                    target.mode_changed();
                }
                let (done, answer) = mpsc::channel();
                let target = target.clone();
                std::thread::spawn(move || {
                    let _ = done.send(target.rebuild_build("pairs", |_| Ok(())).unwrap());
                });
                let early = answer.recv_timeout(Duration::from_millis(200)).is_ok();
                *slot.lock().unwrap() = Some((early, answer));
            })),
        );
        rt.round(&s);
        s.set_failpoint("view-graph-committed", None);
        let (early, answer) = seen.lock().unwrap().take().expect("the round committed");
        assert!(!early, "the rebuild waits for the round");
        let second = answer.recv_timeout(Duration::from_secs(30)).unwrap();
        let head = s.head_commit().seq;
        let end = |build| {
            rt.wait_build("pairs", build, Duration::from_secs(5), &|| Ok(()))
                .unwrap()
        };
        assert_eq!(end(&first).state, ViewState::Current);
        assert_eq!(end(&first).output_commit, Some(head));
        let info = rt.get(&s, "pairs").unwrap();
        assert_eq!(info.state, ViewState::Building);
        assert_eq!(info.output_commit, Some(head));
        rt.round(&s);
        assert_eq!(end(&second).state, ViewState::Current);
        assert_eq!(
            s.head_commit().seq,
            head,
            "the graph holds the result already"
        );
        assert_eq!(triples(&s, OUT).len(), 3);
        rt.close(&s);
    }
}

/// A replacement keeps the former graph reserved until the new definition is durable. A
/// refused one changes nothing, and after a crash the definition on disk decides.
#[test]
fn a_replacement_keeps_the_former_graph_reserved() {
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    upd(&s, THREE);
    upd(&s, "INSERT DATA { GRAPH <urn:full> { <urn:a> <urn:p> 1 } }");
    let rt = runtime(&s, dir.path());
    rt.put(&s, "one", named("urn:g")).unwrap();
    rt.round(&s);
    let record = graphs::read(&s).unwrap().0;
    let mut everywhere = named("urn:full");
    everywhere.branches = vec!["*".into()];
    for def in [named("urn:full"), everywhere] {
        let e = rt.put(&s, "one", def).unwrap_err();
        assert_eq!(e.code(), "view-graph", "{e}");
        assert_eq!(graphs::read(&s).unwrap().0, record);
    }
    let head = s.head_commit().seq;

    s.set_failpoint(
        "view-definition-writing",
        Some(Arc::new(|_| panic!("crash"))),
    );
    let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt.put(&s, "one", named("urn:h"))
    }));
    assert!(r.is_err());
    s.set_failpoint("view-definition-writing", None);
    assert_eq!(
        graphs::read(&s).unwrap().0.reserved(),
        ["urn:g", "urn:h"],
        "both are reserved until the definition is written"
    );
    drop(rt);
    drop(s);
    let s = open(dir.path());
    let rt = runtime(&s, dir.path());
    rt.round(&s);
    assert_eq!(graphs::read(&s).unwrap().0, record);
    assert!(matches!(
        rt.get(&s, "one").unwrap().state,
        ViewState::Current
    ));
    assert_eq!(s.head_commit().seq, head);
    assert_eq!(triples(&s, "urn:g").len(), 3);
    rt.close(&s);
}

/// A deletion with its graph that waits for a replacement of the view drops the graph of
/// the definition that it removes, not the one that was there when it was asked.
#[test]
fn a_deletion_drops_the_graph_of_the_definition_it_removes() {
    use std::sync::mpsc;
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    upd(&s, THREE);
    let rt = runtime(&s, dir.path());
    rt.put(&s, "one", named("urn:g")).unwrap();
    rt.round(&s);
    let (entered_tx, entered) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(Some((entered_tx, release_rx)));
    s.set_failpoint(
        "managed-reader-raised",
        Some(Arc::new(move |_| {
            let waiting = gate.lock().unwrap().take();
            if let Some((entered, release)) = waiting {
                entered.send(()).unwrap();
                release.recv().unwrap();
            }
        })),
    );
    std::thread::scope(|t| {
        let put = t.spawn(|| rt.put(&s, "one", named("urn:h")).map(drop));
        entered.recv().unwrap();
        let delete = t.spawn(|| rt.remove(&s, "one", true, |_| Ok(())));
        // the deletion has read the view by now, or reads it later: both must hold
        std::thread::sleep(std::time::Duration::from_millis(200));
        release.send(()).unwrap();
        put.join().unwrap().unwrap();
        delete.join().unwrap().unwrap();
    });
    s.set_failpoint("managed-reader-raised", None);
    assert!(rt.get(&s, "one").is_err());
    assert_eq!(triples(&s, "urn:g").len(), 3, "the former graph is kept");
    assert!(graphs::read(&s).unwrap().0.reserved().is_empty());
    rt.close(&s);
}

/// Commits that run out of time suspend the view after a few attempts, while waiting for
/// another writer does not count against it.
#[test]
fn only_timeouts_of_the_write_itself_suspend() {
    use std::sync::mpsc;
    use std::time::Duration;
    let dir = tempfile::tempdir().unwrap();
    let s = open(dir.path());
    upd(&s, THREE);
    let limit = Duration::from_millis(500);
    let rt = Runtime::open(
        Some(dir.path().to_path_buf()),
        s.dataset_id(),
        RuntimeOptions {
            pass_timeout: limit,
            ..Default::default()
        },
    );
    rt.set_host(Arc::new(OpenHost));
    rt.put(&s, "pairs", ViewDef::graph(PAIRS)).unwrap();
    rt.round(&s);
    assert_eq!(triples(&s, OUT).len(), 3);

    upd(&s, "INSERT DATA { <urn:d> <urn:in> <urn:t2> }");
    let (held_tx, held) = mpsc::channel();
    let (release, release_rx) = mpsc::channel::<()>();
    let store = &s;
    std::thread::scope(|t| {
        t.spawn(move || {
            let txn = store
                .try_write_with(CommitKind::Update, Default::default())
                .unwrap();
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(txn);
        });
        held.recv().unwrap();
        for _ in 0..4 {
            rt.round(&s);
        }
        release.send(()).unwrap();
    });
    assert_eq!(triples(&s, OUT).len(), 3);
    rt.round(&s);
    assert_eq!(triples(&s, OUT).len(), 4, "the view waited for the writer");

    upd(&s, "INSERT DATA { <urn:e> <urn:in> <urn:t2> }");
    s.set_failpoint(
        "view-graph-applied",
        Some(Arc::new(move |_| {
            std::thread::sleep(limit + Duration::from_millis(50));
        })),
    );
    for attempt in 1..=3 {
        rt.round(&s);
        let state = rt.get(&s, "pairs").unwrap().state;
        assert_eq!(
            matches!(state, ViewState::Suspended { .. }),
            attempt == 3,
            "{state:?} after {attempt}"
        );
    }
    s.set_failpoint("view-graph-applied", None);
    assert!(suspended(&rt, &s, "pairs").starts_with("pass-timeout"));
    assert_eq!(triples(&s, OUT).len(), 4);
    rt.rebuild("pairs").unwrap();
    rt.round(&s);
    assert_eq!(triples(&s, OUT).len(), 5);
    rt.close(&s);
}

/// Memory that is returned while a graph view's lock is held, as by a commit that also
/// maintains a table view, can call a waiter of the pool back on the same thread. A
/// callback that changes a graph view runs once the lock is released, whether a round
/// writes the graph, a removal drops it or a definition is installed.
#[test]
fn a_pool_waiter_can_change_a_view_when_a_graph_commit_returns_memory() {
    use sparkles_core::sparql::pool::QueryPool;
    use std::sync::{Mutex, mpsc};
    use std::time::Duration;
    const WAIT: Duration = Duration::from_secs(20);
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Case {
        Publication,
        Removal,
        Definition,
    }
    for case in [Case::Publication, Case::Removal, Case::Definition] {
        let dir = tempfile::tempdir().unwrap();
        let s = Arc::new(open(dir.path()));
        upd(&s, THREE);
        let pool = QueryPool::new(128 << 20);
        let rt = Runtime::open_with_pool(
            Some(dir.path().to_path_buf()),
            s.dataset_id(),
            RuntimeOptions::default(),
            Some(pool.clone()),
        );
        rt.set_host(Arc::new(OpenHost));
        rt.put(&s, "pairs", ViewDef::graph(PAIRS)).unwrap();
        // maintained inside the commits that write the graph
        let copy = ViewDef {
            maintenance: Maintenance::Commit,
            ..ViewDef::table(format!(
                "SELECT ?a ?t WHERE {{ GRAPH <{OUT}> {{ ?a <urn:with> ?t }} }}"
            ))
        };
        rt.put(&s, "copy", copy).unwrap();
        rt.round(&s);
        let copied = || {
            let info = rt.get(&s, "copy").unwrap();
            assert_eq!(info.state, ViewState::Current, "{case:?}");
            info.rows
        };
        assert_eq!(copied(), 3, "{case:?}");
        if case == Case::Publication {
            upd(&s, "INSERT DATA { <urn:d> <urn:in> <urn:t2> }");
        }

        let failpoint = match case {
            Case::Definition => "view-definition-writing",
            _ => "before-publish-gate",
        };
        let (changed_tx, changed) = mpsc::channel();
        let armed = AtomicBool::new(true);
        let (store, runtime) = (s.clone(), rt.clone());
        s.set_failpoint(
            failpoint,
            Some(Arc::new(move |_| {
                if !armed.swap(false, Ordering::SeqCst) {
                    return;
                }
                // a waiter for more than is free, which the return of the grant wakes
                let need = 16u64 << 20;
                let grant = pool.try_grant(2 * need).unwrap();
                let filler = pool
                    .try_grant(pool.capacity() - pool.granted() - need / 2)
                    .unwrap();
                let held = Arc::new(Mutex::new(None));
                let (waiting, changed) = (held.clone(), changed_tx.clone());
                let (store, runtime) = (store.clone(), runtime.clone());
                let ticket = pool.enter(
                    need,
                    Some(Arc::new(move || {
                        // it is called back once, and leaves the queue first
                        let waiter = waiting.lock().unwrap().take();
                        if waiter.is_none() {
                            return;
                        }
                        drop(waiter);
                        let done = match case {
                            Case::Publication => runtime.rebuild("pairs"),
                            _ => runtime.put(&store, "again", named("urn:again")).map(drop),
                        };
                        let _ = changed.send(done.map_err(|e| e.to_string()));
                    })),
                );
                *held.lock().unwrap() = Some((ticket, filler));
                drop(grant);
            })),
        );
        // a callback that waits for its own thread never returns
        let (ended_tx, ended) = mpsc::channel();
        let worker = {
            let (s, rt) = (s.clone(), rt.clone());
            std::thread::spawn(move || {
                match case {
                    Case::Publication => assert!(rt.round(&s)),
                    Case::Removal => rt.remove(&s, "pairs", true, |_| Ok(())).unwrap(),
                    Case::Definition => {
                        rt.put(&s, "other", named("urn:other")).unwrap();
                    }
                }
                ended_tx.send(()).unwrap();
            })
        };
        let done = changed.recv_timeout(WAIT);
        assert_eq!(done, Ok(Ok(())), "{case:?}: the callback changes a view");
        ended.recv_timeout(WAIT).expect("the operation returns");
        worker.join().unwrap();
        s.set_failpoint(failpoint, None);

        rt.round(&s);
        rt.round(&s);
        let rows = match case {
            Case::Publication => 4,
            Case::Removal => 0,
            Case::Definition => 3,
        };
        assert_eq!(triples(&s, OUT).len(), rows, "{case:?}");
        assert_eq!(copied(), rows as u64, "{case:?}");
        if case == Case::Publication {
            let info = rt.get(&s, "pairs").unwrap();
            assert_eq!(info.state, ViewState::Current, "{case:?}");
        } else {
            assert_eq!(triples(&s, "urn:again").len(), 3, "{case:?}");
        }
        rt.close(&s);
    }
}
