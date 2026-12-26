//! Table views maintained inside the commit (spec F13 §3.3, item 421).

use super::live::{LiveEvent, LiveOptions};
use super::runtime::{Host, OpenHost, PASS_CANCEL, Runtime, RuntimeOptions};
use super::views::{self, Maintenance, OnFailure, ViewDef, ViewState};
use oxrdf::Term;
use rand::rngs::StdRng;
use rand::{RngExt, SeedableRng};
use sparkles_core::access::GraphAccess;
use sparkles_core::commit::CommitKind;
use sparkles_core::error::{Error, Result};
use sparkles_core::guard::{PublishHook, WriteOptions};
use sparkles_core::sparql::update::update;
use sparkles_core::sparql::viewsvc::ViewRead;
use sparkles_core::sparql::{self, QueryOptions};
use sparkles_core::store::{Fallback, Snapshot, Store, StoreOptions};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

const PREFIX: &str = "PREFIX : <http://ex/> ";
const COUNTS: &str = "SELECT ?v (COUNT(?s) AS ?n) WHERE { ?s :v ?v } GROUP BY ?v";
const QUERIES: [&str; 5] = [
    COUNTS,
    "SELECT ?s ?v ?w WHERE { ?s :v ?v OPTIONAL { ?s :w ?w } }",
    "SELECT DISTINCT ?v WHERE { ?s :v ?v FILTER NOT EXISTS { ?s :w ?w } }",
    "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY ?v ?s LIMIT 5",
    "SELECT ?a ?b WHERE { ?a :next+ ?b }",
];

fn q(text: &str) -> String {
    format!("{PREFIX}{text}")
}

fn upd(s: &Store, text: &str) -> Result<()> {
    update(s, &q(text), &QueryOptions::default()).map(drop)
}

fn at_commit(text: &str) -> ViewDef {
    ViewDef {
        maintenance: Maintenance::Commit,
        ..ViewDef::table(q(text))
    }
}

fn guarding(text: &str) -> ViewDef {
    ViewDef {
        on_failure: Some(OnFailure::Reject),
        ..at_commit(text)
    }
}

/// A runtime whose reads of a view behind the store fail at once, so that a test which
/// runs no round sees what the commits themselves maintained.
fn runtime(s: &Store, root: Option<std::path::PathBuf>) -> Arc<Runtime> {
    let options = RuntimeOptions {
        view_wait: Duration::from_millis(20),
        ..Default::default()
    };
    let rt = Runtime::open(root, s.dataset_id(), options);
    rt.set_host(Arc::new(OpenHost));
    rt
}

fn show(rows: impl IntoIterator<Item = (Vec<Option<Term>>, i64)>) -> Vec<String> {
    let mut out = Vec::new();
    for (row, n) in rows {
        let text = row
            .iter()
            .map(|t| t.as_ref().map_or("UNDEF".into(), Term::to_string))
            .collect::<Vec<_>>()
            .join(" ");
        out.extend(std::iter::repeat_n(text, n as usize));
    }
    out.sort();
    out
}

fn read(rt: &Runtime, snap: &Arc<Snapshot>, name: &str) -> Result<Vec<String>> {
    let r = rt.read(&ViewRead {
        name,
        at: snap.commit,
        snap: Some(snap),
        allow_stale: false,
        caller: None,
        deadline: None,
        aggregate_errors: None,
        memory_parent: None,
        memory_pool: None,
        max_memory_bytes: None,
    })?;
    assert_eq!(r.commit, snap.commit);
    Ok(show(r.rows.iter().cloned()))
}

fn oracle(snap: &Arc<Snapshot>, text: &str) -> Vec<String> {
    let o = QueryOptions {
        no_cache: true,
        ..Default::default()
    };
    let r = sparql::query(snap.clone(), &q(text), &o).expect("oracle");
    show(r.test_application_rows().into_iter().map(|r| (r, 1)))
}

fn state(rt: &Runtime, s: &Store, name: &str) -> ViewState {
    rt.get(s, name).expect("the view").state
}

fn change(rng: &mut StdRng) -> String {
    let mut text = String::new();
    for _ in 0..rng.random_range(1..5) {
        let (i, j) = (rng.random_range(0..20u32), rng.random_range(0..20u32));
        text += &match rng.random_range(0..6) {
            0 => format!("INSERT DATA {{ :s{i} :v {j} }} ; "),
            1 => format!("DELETE WHERE {{ :s{i} :v ?o }} ; "),
            2 => format!("INSERT DATA {{ :s{i} :w {j} }} ; "),
            3 => format!("DELETE DATA {{ :s{i} :w {j} }} ; "),
            4 => format!("INSERT DATA {{ :s{i} :next :s{j} }} ; "),
            _ => format!("DELETE WHERE {{ :s{i} :next ?o }} ; "),
        };
    }
    text
}

/// Cancels the passes of this thread while it lives.
struct FailPasses;

impl FailPasses {
    fn arm() -> FailPasses {
        PASS_CANCEL.with(|c| *c.borrow_mut() = Some(Arc::new(AtomicBool::new(true))));
        FailPasses
    }
}

impl Drop for FailPasses {
    fn drop(&mut self) {
        PASS_CANCEL.with(|c| *c.borrow_mut() = None);
    }
}

/// Every commit leaves its views at its own state, with no round in between, for small
/// commits, bulk loads and commits after a compaction.
#[test]
fn a_commit_publishes_its_views() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions::default().with_bulk_threshold(60);
    for s in [
        Store::in_memory(options.clone()),
        Store::open(dir.path(), options).unwrap(),
    ] {
        let mut rng = StdRng::seed_from_u64(421);
        let rt = runtime(&s, None);
        for (i, text) in QUERIES.iter().enumerate() {
            rt.put(&s, &format!("v{i}"), at_commit(text)).unwrap();
        }
        rt.round(&s);
        let passes = rt.get(&s, "v0").unwrap().passes;
        for n in 0..60 {
            if n % 20 == 13 {
                let lines: String = (0..400)
                    .map(|i| format!("<http://ex/b{n}x{i}> <http://ex/v> \"{}\" .\n", i % 7))
                    .collect();
                let source = sparkles_core::io::Source::from_bytes(
                    lines.into_bytes(),
                    sparkles_core::io::RdfFormat::NTriples,
                    None,
                );
                assert!(s.load_as(&[source], CommitKind::Load).unwrap().commit.bulk);
            } else {
                upd(&s, &change(&mut rng)).unwrap();
            }
            let snap = s.snapshot();
            for (i, text) in QUERIES.iter().enumerate() {
                let name = format!("v{i}");
                assert_eq!(state(&rt, &s, &name), ViewState::Current, "{text} at {n}");
                assert_eq!(
                    read(&rt, &snap, &name).unwrap(),
                    oracle(&snap, text),
                    "{text} at {n}"
                );
            }
            if n == 30 {
                s.compact().unwrap();
            }
        }
        assert!(rt.get(&s, "v0").unwrap().passes > passes);
        assert!(!rt.round(&s), "nothing is left for a round");
    }
}

/// With a view maintained at commit, a commit is made durable by itself, and it joins
/// groups again once the view is gone.
#[test]
fn commits_leave_the_group_while_a_view_needs_them() {
    let dir = tempfile::tempdir().unwrap();
    let options = StoreOptions {
        group_commit: true,
        ..Default::default()
    };
    let s = Store::open(dir.path(), options).unwrap();
    let rt = runtime(&s, None);
    let fell = |s: &Store| s.commit_metrics().fallbacks[Fallback::View as usize];
    upd(&s, "INSERT DATA { :a :v 1 }").unwrap();
    rt.put(&s, "async", ViewDef::table(q(COUNTS))).unwrap();
    rt.round(&s);
    upd(&s, "INSERT DATA { :b :v 1 }").unwrap();
    assert_eq!(fell(&s), 0);
    rt.put(&s, "v", at_commit(COUNTS)).unwrap();
    rt.round(&s);
    upd(&s, "INSERT DATA { :c :v 1 }").unwrap();
    upd(&s, "INSERT DATA { :d :v 1 }").unwrap();
    assert_eq!(fell(&s), 2);
    // the view after the commit is maintained by rounds
    assert_eq!(
        state(&rt, &s, "async"),
        ViewState::Behind { commits: 2 },
        "the asynchronous view has a circuit of its own"
    );
    rt.delete("v").unwrap();
    upd(&s, "INSERT DATA { :e :v 1 }").unwrap();
    assert_eq!(fell(&s), 2);
}

/// Without `onFailure`, a failed pass suspends its view and the write goes through.
#[test]
fn a_failed_pass_suspends_its_view_and_not_the_write() {
    let s = Store::in_memory(StoreOptions::default());
    let rt = runtime(&s, None);
    rt.put(&s, "v", at_commit(COUNTS)).unwrap();
    rt.round(&s);
    let failing = FailPasses::arm();
    upd(&s, "INSERT DATA { :a :v 1 }").unwrap();
    drop(failing);
    assert_eq!(oracle(&s.snapshot(), COUNTS).len(), 1);
    assert!(
        matches!(state(&rt, &s, "v"), ViewState::Suspended { reason } if reason.starts_with("pass-failed: pass-timeout")),
    );
    assert_eq!(
        read(&rt, &s.snapshot(), "v").unwrap_err().code(),
        "view-suspended"
    );
    // a suspended view costs the next commits nothing and stays as it is
    upd(&s, "INSERT DATA { :b :v 1 }").unwrap();
    rt.round(&s);
    assert!(matches!(state(&rt, &s, "v"), ViewState::Suspended { .. }));
    rt.rebuild("v").unwrap();
    rt.round(&s);
    upd(&s, "INSERT DATA { :c :v 2 }").unwrap();
    let snap = s.snapshot();
    assert_eq!(read(&rt, &snap, "v").unwrap(), oracle(&snap, COUNTS));
}

/// With `onFailure: reject`, a failed pass refuses the write. Every view maintained at
/// commit stays at the state that is still published, the one whose pass had already run
/// included, and the next write runs their passes again.
#[test]
fn a_rejecting_view_refuses_the_write_it_cannot_follow() {
    let dir = tempfile::tempdir().unwrap();
    for s in [
        Store::in_memory(StoreOptions::default()),
        Store::open(dir.path(), StoreOptions::default()).unwrap(),
    ] {
        let rt = runtime(&s, None);
        rt.put(&s, "guard", guarding(COUNTS)).unwrap();
        for (i, text) in QUERIES.iter().enumerate() {
            rt.put(&s, &format!("v{i}"), at_commit(text)).unwrap();
        }
        upd(&s, "INSERT DATA { :a :v 1 ; :w 2 ; :next :b }").unwrap();
        rt.round(&s);
        for round in [false, true] {
            let head = s.head_commit().seq;
            let failing = FailPasses::arm();
            let refused = upd(&s, "INSERT DATA { :b :v 1 }").unwrap_err();
            drop(failing);
            assert_eq!(refused.code(), "view-maintenance");
            assert!(refused.to_string().contains("\"guard\""), "{refused}");
            assert_eq!(s.head_commit().seq, head, "nothing was published");
            if round {
                rt.round(&s);
                let snap = s.snapshot();
                assert_eq!(read(&rt, &snap, "guard").unwrap(), oracle(&snap, COUNTS));
            }
            // without a round the next commit evaluates the discarded states first
            upd(
                &s,
                "INSERT DATA { :c :v 1 } ; DELETE DATA { :c :v 1 } ; INSERT DATA { [] :v 3 }",
            )
            .unwrap();
            let snap = s.snapshot();
            assert_eq!(snap.commit, head + 1);
            assert_eq!(read(&rt, &snap, "guard").unwrap(), oracle(&snap, COUNTS));
            // The passes of the views that suspend failed with the guard's, in a commit
            // that never was, so none of them is suspended.
            for (i, text) in QUERIES.iter().enumerate() {
                let name = format!("v{i}");
                assert_eq!(state(&rt, &s, &name), ViewState::Current, "{text}");
                assert_eq!(read(&rt, &snap, &name).unwrap(), oracle(&snap, text));
            }
        }
    }
}

/// A view whose pass fails is suspended by the commit, so a commit that is abandoned after
/// the pass suspends nothing. The next commit or round evaluates the view again.
#[test]
fn an_abandoned_commit_suspends_no_view() {
    for (recover_by_round, attempts) in [(true, 1), (false, 1), (false, 3)] {
        let s = Store::in_memory(StoreOptions::default());
        let rt = runtime(&s, None);
        for (i, text) in QUERIES.iter().enumerate() {
            rt.put(&s, &format!("v{i}"), at_commit(text)).unwrap();
        }
        upd(&s, "INSERT DATA { :a :v 1 ; :next :b }").unwrap();
        rt.round(&s);
        let head = s.head_commit().seq;
        // from the second attempt on, the evaluation at the published state fails too
        for _ in 0..attempts {
            let failing = FailPasses::arm();
            let mut t = s.write_with(
                CommitKind::Update,
                WriteOptions {
                    before_publish: Some(PublishHook::new(|| {
                        Err(Error::invalid("refused after the passes"))
                    })),
                    ..Default::default()
                },
            );
            let quad = oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked("http://ex/new"),
                oxrdf::NamedNode::new_unchecked("http://ex/v"),
                oxrdf::Literal::new_simple_literal("never published"),
                oxrdf::GraphName::DefaultGraph,
            );
            let ids = t.encode_quad(&quad, &mut Default::default()).unwrap();
            t.insert(ids).unwrap();
            let e = t.commit().unwrap_err();
            drop(failing);
            assert!(e.to_string().contains("refused after the passes"), "{e}");
            assert_eq!(s.head_commit().seq, head);
            for i in 0..QUERIES.len() {
                assert_eq!(state(&rt, &s, &format!("v{i}")), ViewState::Building);
            }
        }
        if recover_by_round {
            rt.round(&s);
        } else {
            upd(&s, "INSERT DATA { :c :v 1 }").unwrap();
        }
        let snap = s.snapshot();
        for (i, text) in QUERIES.iter().enumerate() {
            let name = format!("v{i}");
            assert_eq!(state(&rt, &s, &name), ViewState::Current, "{text}");
            assert_eq!(read(&rt, &snap, &name).unwrap(), oracle(&snap, text));
        }
    }
}

/// A commit that fails after the passes leaves the views at the published state, and a
/// dry run does not run them.
#[test]
fn a_commit_that_fails_after_its_passes_leaves_no_trace() {
    let dir = tempfile::tempdir().unwrap();
    for s in [
        Store::in_memory(StoreOptions::default()),
        Store::open(dir.path(), StoreOptions::default()).unwrap(),
    ] {
        let rt = runtime(&s, None);
        for (i, text) in QUERIES.iter().enumerate() {
            let def = if i == 0 {
                guarding(text)
            } else {
                at_commit(text)
            };
            rt.put(&s, &format!("v{i}"), def).unwrap();
        }
        upd(&s, "INSERT DATA { :a :v 1 ; :next :b }").unwrap();
        rt.round(&s);
        let before = s.snapshot();
        let insert = |o: WriteOptions| {
            let mut t = s.write_with(CommitKind::Update, o);
            let quad = oxrdf::Quad::new(
                oxrdf::NamedNode::new_unchecked("http://ex/new"),
                oxrdf::NamedNode::new_unchecked("http://ex/v"),
                oxrdf::Literal::new_simple_literal("never published"),
                oxrdf::GraphName::DefaultGraph,
            );
            let ids = t.encode_quad(&quad, &mut Default::default()).unwrap();
            t.insert(ids).unwrap();
            t.commit()
        };
        let passes = rt.get(&s, "v0").unwrap().passes;
        insert(WriteOptions {
            dry_run: Some(Default::default()),
            ..Default::default()
        })
        .unwrap_err();
        assert_eq!(rt.get(&s, "v0").unwrap().passes, passes);
        assert_eq!(state(&rt, &s, "v0"), ViewState::Current);
        let e = insert(WriteOptions {
            before_publish: Some(PublishHook::new(|| {
                Err(Error::invalid("refused after the passes"))
            })),
            ..Default::default()
        })
        .unwrap_err();
        assert!(e.to_string().contains("refused after the passes"), "{e}");
        assert_eq!(s.snapshot().commit, before.commit);
        assert_eq!(state(&rt, &s, "v0"), ViewState::Building);
        rt.round(&s);
        for (i, text) in QUERIES.iter().enumerate() {
            assert_eq!(
                read(&rt, &before, &format!("v{i}")).unwrap(),
                oracle(&before, text)
            );
        }
        upd(&s, "INSERT DATA { :c :v 1 }").unwrap();
        let snap = s.snapshot();
        for (i, text) in QUERIES.iter().enumerate() {
            assert_eq!(
                read(&rt, &snap, &format!("v{i}")).unwrap(),
                oracle(&snap, text)
            );
        }
    }
}

struct Switching(parking_lot::Mutex<Option<super::Inference>>);

impl Host for Switching {
    fn access(&self, _: Option<&str>) -> Result<Option<Arc<GraphAccess>>> {
        Ok(None)
    }
    fn stored_query(&self, _: &str) -> Result<String> {
        Err(Error::NotFound("none".into()))
    }
    fn inference(&self) -> Option<super::Inference> {
        self.0.lock().clone()
    }
}

/// A view whose change cannot be computed from the commit's is refused when it is defined,
/// and one whose dataset turns to inference later is suspended.
#[test]
fn a_view_that_evaluates_again_is_not_maintained_at_commit() {
    let s = Store::in_memory(StoreOptions::default());
    let rt = runtime(&s, None);
    let recompute = "SELECT ?s WHERE { ?s :v ?v } ORDER BY (EXISTS { ?s :w ?w }) ?s LIMIT 2";
    assert!(
        rt.explain(&q(recompute), None).unwrap().1.has_recompute(),
        "the example needs a recompute operator"
    );
    let e = rt.put(&s, "v", at_commit(recompute)).unwrap_err();
    assert_eq!(e.code(), "commit-maintenance", "{e}");
    let inferred = || super::Inference::new(None, vec!["urn:inferred".into()]);
    let host = Arc::new(Switching(parking_lot::Mutex::new(inferred())));
    rt.set_host(host.clone());
    let e = rt.put(&s, "v", at_commit(COUNTS)).unwrap_err();
    assert_eq!(e.code(), "commit-maintenance", "{e}");
    *host.0.lock() = None;
    rt.mode_changed();
    rt.put(&s, "v", at_commit(COUNTS)).unwrap();
    rt.round(&s);
    upd(&s, "INSERT DATA { :a :v 1 }").unwrap();
    assert_eq!(state(&rt, &s, "v"), ViewState::Current);
    *host.0.lock() = inferred();
    rt.mode_changed();
    // the commit neither runs the pass nor waits for the switch
    upd(&s, "INSERT DATA { :b :v 1 }").unwrap();
    rt.round(&s);
    assert!(
        matches!(state(&rt, &s, "v"), ViewState::Suspended { reason } if reason.starts_with("commit-maintenance")),
    );
    *host.0.lock() = None;
    rt.mode_changed();
    rt.round(&s);
    rt.rebuild("v").unwrap();
    rt.round(&s);
    upd(&s, "INSERT DATA { :c :v 1 }").unwrap();
    let snap = s.snapshot();
    assert_eq!(read(&rt, &snap, "v").unwrap(), oracle(&snap, COUNTS));
}

/// The members are written at format 3, a lower format with them is refused, and a
/// reopened dataset goes on maintaining the view at commit from its checkpoint.
#[test]
fn definitions_persist_at_format_three() {
    let mut def = guarding(COUNTS);
    let bytes = views::to_bytes(&def, None).unwrap();
    let mut json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(json["format"], 3);
    assert_eq!(views::parse("view.json", &bytes).unwrap().0, def);
    for format in [1, 2] {
        json["format"] = format.into();
        let e = views::parse("view.json", &serde_json::to_vec(&json).unwrap());
        assert!(matches!(e, Err(Error::Corrupt(_))), "format {format}");
    }
    def.maintenance = Maintenance::Async;
    assert_eq!(def.check().unwrap_err().code(), "invalid-view");
    assert_eq!(views::running_format(&ViewDef::table(q(COUNTS))), 1);

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    {
        let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
        let rt = runtime(&s, Some(root.clone()));
        rt.put(&s, "v", guarding(COUNTS)).unwrap();
        rt.round(&s);
        upd(&s, "INSERT DATA { :a :v 1 . :b :v 1 }").unwrap();
        rt.close(&s);
        // the runtime is closed: this commit is the store's alone
        upd(&s, "INSERT DATA { :c :v 2 }").unwrap();
    }
    let s = Store::open(dir.path(), StoreOptions::default()).unwrap();
    let rt = runtime(&s, Some(root));
    rt.attach_for_test(&s);
    assert_eq!(rt.stats(&s).loaded, 1, "the checkpoint was read");
    assert!(matches!(
        state(&rt, &s, "v"),
        ViewState::Behind { commits: 1 }
    ));
    // The commit it missed is no longer in memory, and the change feed waits for the
    // writer. The commit leaves the view to a round, and the next one maintains it.
    upd(&s, "INSERT DATA { :d :v 2 }").unwrap();
    assert!(matches!(
        state(&rt, &s, "v"),
        ViewState::Behind { commits: 2 }
    ));
    rt.round(&s);
    assert_eq!(state(&rt, &s, "v"), ViewState::Current);
    upd(&s, "INSERT DATA { :e :v 3 }").unwrap();
    let snap = s.snapshot();
    assert_eq!(state(&rt, &s, "v"), ViewState::Current);
    assert_eq!(read(&rt, &snap, "v").unwrap(), oracle(&snap, COUNTS));
}

/// Readers beside a writer and a worker always find the view of the commit they read, and
/// definitions change meanwhile without a deadlock.
#[test]
fn readers_find_the_view_of_every_commit_they_see() {
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(dir.path(), StoreOptions::default()).unwrap());
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    rt.put(&s, "v", at_commit(COUNTS)).unwrap();
    rt.round(&s);
    let owned = s.clone();
    let worker = rt
        .spawn_worker("commit-views".into(), s.subscribe_commits(), move || {
            Some(owned.clone())
        })
        .unwrap();
    let live = rt
        .live(&s, &q(COUNTS), None, &LiveOptions::default())
        .unwrap();
    let done = AtomicBool::new(false);
    std::thread::scope(|scope| {
        for _ in 0..3 {
            scope.spawn(|| {
                while !done.load(Ordering::Acquire) {
                    let snap = s.snapshot();
                    match read(&rt, &snap, "v") {
                        Ok(rows) => assert_eq!(rows, oracle(&snap, COUNTS)),
                        // more commits were made meanwhile than the view keeps
                        Err(e) => assert_eq!(e.code(), "view-ahead", "{e}"),
                    }
                }
            });
        }
        scope.spawn(|| {
            let mut n = 0;
            while !done.load(Ordering::Acquire) {
                n += 1;
                let text = QUERIES[n % QUERIES.len()];
                rt.put(&s, "other", at_commit(text)).unwrap();
                std::thread::sleep(Duration::from_millis(3));
                rt.delete("other").unwrap();
            }
        });
        let mut rng = StdRng::seed_from_u64(7);
        for _ in 0..200 {
            upd(&s, &change(&mut rng)).unwrap();
        }
        done.store(true, Ordering::Release);
    });
    // the live query of the same text has a circuit of its own, which the worker runs
    assert!(matches!(live.try_next(), Some(LiveEvent::Snapshot { .. })));
    assert_eq!(state(&rt, &s, "v"), ViewState::Current);
    drop(live);
    rt.close(&s);
    worker.join().unwrap();
}
