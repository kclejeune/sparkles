//! The runtime's acceptance examples (spec F13 §10).

use super::live::{LiveEvent, LiveOptions};
use super::runtime::{Host, OpenHost, Runtime, RuntimeOptions};
use super::views::{ViewDef, ViewState};
use oxrdf::Term;
use sparkles_core::access::{
    Caller, GraphAccess, GraphRule, Graphs, Limits, Protection, Rule, TripleRules,
};
use sparkles_core::io::RdfFormat;
use sparkles_core::sparql::viewsvc::ViewRead;
use sparkles_core::sparql::{self, QueryOptions};
use sparkles_core::store::{Store, StoreOptions};
use std::sync::Arc;
use std::time::Duration;

const PREFIX: &str = "PREFIX : <http://ex/> PREFIX org: <http://www.w3.org/ns/org#> \
                      PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#> \
                      PREFIX foaf: <http://xmlns.com/foaf/0.1/> ";
const DATA: &str = r#"
@prefix : <http://ex/> .
@prefix org: <http://www.w3.org/ns/org#> .
:a org:memberOf :t1 . :b org:memberOf :t1 . :c org:memberOf :t2 .
:a :age 30 . :b :age 40 . :c :age 50 .
"#;
const TEAM_SIZES: &str =
    "SELECT ?team (COUNT(?p) AS ?n) WHERE { ?p org:memberOf ?team } GROUP BY ?team";

fn q(s: &str) -> String {
    format!("{PREFIX}{s}")
}

fn load(s: &Store) {
    s.load(&[sparkles_core::io::Source::from_bytes(
        DATA.as_bytes().to_vec(),
        RdfFormat::Turtle,
        None,
    )])
    .expect("load");
}

fn upd(s: &Store, u: &str) {
    sparkles_core::sparql::update::update(s, &q(u), &QueryOptions::default()).expect("update");
}

fn runtime(s: &Store, root: Option<std::path::PathBuf>) -> Arc<Runtime> {
    let rt = Runtime::open(root, s.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(OpenHost));
    rt
}

fn show(t: &Option<Term>) -> String {
    match t {
        None => "UNDEF".into(),
        Some(Term::NamedNode(n)) => n.as_str().trim_start_matches("http://ex/").to_string(),
        Some(Term::Literal(l)) => l.value().to_string(),
        Some(t) => t.to_string(),
    }
}

fn rows_of(rows: &[(Vec<Option<Term>>, i64)]) -> Vec<String> {
    let mut out: Vec<String> = rows
        .iter()
        .flat_map(|(r, w)| {
            let s = r.iter().map(show).collect::<Vec<_>>().join(" ");
            std::iter::repeat_n(s, *w as usize)
        })
        .collect();
    out.sort();
    out
}

fn read(
    rt: &Runtime,
    s: &Store,
    name: &str,
    caller: Option<&Arc<GraphAccess>>,
) -> sparkles_core::Result<Vec<String>> {
    let snap = s.snapshot();
    let r = rt.read(&ViewRead {
        name,
        at: snap.commit,
        snap: Some(&snap),
        allow_stale: false,
        caller,
        deadline: None,
        aggregate_errors: None,
        memory_parent: None,
        memory_pool: None,
        max_memory_bytes: None,
    })?;
    Ok(rows_of(&r.rows))
}

fn oracle(s: &Store, query: &str, graphs: Option<Arc<GraphAccess>>) -> Vec<String> {
    let r = sparql::query(
        s.snapshot(),
        &q(query),
        &QueryOptions {
            graphs,
            no_cache: true,
            ..Default::default()
        },
    )
    .expect("oracle");
    let rows: Vec<(Vec<Option<Term>>, i64)> = r
        .test_application_rows()
        .into_iter()
        .map(|r| (r, 1))
        .collect();
    rows_of(&rows)
}

fn live_rows(e: &LiveEvent) -> (Vec<String>, Vec<String>) {
    let f = |rows: &[super::live::LiveRow]| {
        let mut v: Vec<String> = rows
            .iter()
            .map(|r| {
                let s = r.terms.iter().map(show).collect::<Vec<_>>().join(" ");
                if r.count == 1 {
                    s
                } else {
                    format!("{s} x{}", r.count)
                }
            })
            .collect();
        v.sort();
        v
    };
    match e {
        LiveEvent::Snapshot { rows, .. } => (Vec::new(), f(rows)),
        LiveEvent::Diff { removed, added, .. } => (f(removed), f(added)),
        other => panic!("not rows: {other:?}"),
    }
}

/// A1 to A4: a view and a live query on `team-sizes` through a run of commits.
#[test]
fn a1_to_a4_team_sizes() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let info = rt
        .put(&s, "team-sizes", ViewDef::table(q(TEAM_SIZES)))
        .expect("put");
    assert!(info.plan.is_some());
    rt.round(&s);
    // A1
    assert_eq!(read(&rt, &s, "team-sizes", None).unwrap(), ["t1 2", "t2 1"]);
    assert_eq!(rt.get(&s, "team-sizes").unwrap().state, ViewState::Current);
    let live = rt
        .live(&s, &q(TEAM_SIZES), None, &LiveOptions::default())
        .expect("live");
    let first = live.try_next().expect("snapshot");
    assert!(matches!(first, LiveEvent::Snapshot { reset: false, .. }));
    assert_eq!(live_rows(&first).1, ["t1 2", "t2 1"]);
    // A2
    upd(&s, "INSERT DATA { :d org:memberOf :t2 }");
    rt.round(&s);
    assert_eq!(read(&rt, &s, "team-sizes", None).unwrap(), ["t1 2", "t2 2"]);
    let e = live.try_next().expect("a diff");
    assert_eq!(live_rows(&e), (vec!["t2 1".into()], vec!["t2 2".into()]));
    assert!(live.try_next().is_none());
    // A3
    let before = rt.get(&s, "team-sizes").unwrap();
    upd(&s, "INSERT DATA { :x foaf:name \"X\" }");
    rt.round(&s);
    let after = rt.get(&s, "team-sizes").unwrap();
    assert_eq!(after.passes, before.passes, "the footprint skips the pass");
    assert_eq!(after.skipped, before.skipped + 1);
    assert_eq!(after.state, ViewState::Current);
    assert!(live.try_next().is_none());
    // A4
    upd(
        &s,
        "DELETE DATA { :a org:memberOf :t1 } ; INSERT DATA { :a org:memberOf :t1 }",
    );
    rt.round(&s);
    assert!(live.try_next().is_none(), "no net change, no diff");
    assert_eq!(read(&rt, &s, "team-sizes", None).unwrap(), ["t1 2", "t2 2"]);
    // the view and the live query share one circuit
    assert_eq!(rt.stats(&s).circuits, 1);
    drop(live);
    rt.round(&s);
    assert_eq!(rt.stats(&s).live_queries, 0);
}

/// A5: OPTIONAL retracts the unbound row when the label arrives.
#[test]
fn a5_optional_label() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let query = "SELECT ?team ?l WHERE { ?p org:memberOf ?team OPTIONAL { ?team rdfs:label ?l } }";
    let live = rt
        .live(&s, &q(query), None, &LiveOptions::default())
        .expect("live");
    let _ = live.try_next();
    upd(&s, "INSERT DATA { :t1 rdfs:label \"One\" }");
    rt.round(&s);
    let e = live.try_next().expect("diff");
    let (rem, add) = live_rows(&e);
    assert_eq!(rem, ["t1 UNDEF x2"]);
    assert_eq!(add, ["t1 One x2"]);
}

fn persistent(dir: &std::path::Path, change_log: bool) -> Store {
    Store::open(
        dir,
        StoreOptions {
            change_log,
            history_max_generations: if change_log { 8 } else { 1 },
            ..Default::default()
        },
    )
    .expect("open")
}

/// A6: after a restart with commits made since the checkpoint, the view applies them
/// from the change log instead of being rebuilt.
#[test]
fn a6_recovery_applies_the_commits_since_the_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = persistent(dir.path(), true);
        load(&s);
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.put(&s, "team-sizes", ViewDef::table(q(TEAM_SIZES)))
            .unwrap();
        rt.round(&s);
        rt.close(&s);
    }
    {
        let s = persistent(dir.path(), true);
        upd(&s, "INSERT DATA { :d org:memberOf :t2 }");
        upd(&s, "INSERT DATA { :e org:memberOf :t3 }");
        upd(&s, "DELETE DATA { :a org:memberOf :t1 }");
    }
    let s = persistent(dir.path(), true);
    let rt = runtime(&s, Some(dir.path().to_path_buf()));
    rt.round(&s);
    let st = rt.stats(&s);
    assert_eq!(st.loaded, 1, "the checkpoint was loaded");
    assert_eq!(st.resets, 0, "applied, not rebuilt");
    assert_eq!(st.passes, 1, "one pass for the three commits");
    assert_eq!(
        read(&rt, &s, "team-sizes", None).unwrap(),
        oracle(&s, TEAM_SIZES, None)
    );
}

const REACH: &str = "SELECT ?a ?b WHERE { ?a foaf:knows+ ?b }";
const REACH_ZERO: &str = "SELECT ?b WHERE { :a foaf:knows* ?b }";

/// The format of a view's only checkpoint.
fn checkpoint_format(dir: &std::path::Path, name: &str) -> u32 {
    let files = super::persist::list(&dir.join(format!("views/{name}/main")));
    assert_eq!(files.len(), 1, "{name}: {files:?}");
    let b = std::fs::read(&files[0].1).unwrap();
    u32::from_le_bytes(b[8..12].try_into().unwrap())
}

/// A view with a fixed-point operator checkpoints in format 2 and a plain one keeps
/// format 1. After a restart both load their checkpoints and apply the commits since,
/// deletions that break a cycle among them.
#[test]
fn fixed_point_views_restart_from_format_2() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = persistent(dir.path(), true);
        load(&s);
        upd(
            &s,
            "INSERT DATA { :a foaf:knows :b . :b foaf:knows :c . :c foaf:knows :a . :c foaf:knows :d }",
        );
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        for (name, query) in [
            ("reach", REACH),
            ("reach0", REACH_ZERO),
            ("teams", TEAM_SIZES),
        ] {
            rt.put(&s, name, ViewDef::table(q(query))).unwrap();
        }
        rt.round(&s);
        rt.close(&s);
    }
    assert_eq!(checkpoint_format(dir.path(), "reach"), 2);
    assert_eq!(checkpoint_format(dir.path(), "reach0"), 2);
    assert_eq!(checkpoint_format(dir.path(), "teams"), 1);
    {
        let s = persistent(dir.path(), true);
        upd(&s, "DELETE DATA { :c foaf:knows :a }");
        upd(&s, "INSERT DATA { :d foaf:knows :e . :e foaf:knows :e }");
        upd(
            &s,
            "DELETE DATA { :b foaf:knows :c } ; INSERT DATA { :b foaf:knows :d }",
        );
    }
    let s = persistent(dir.path(), true);
    let rt = runtime(&s, Some(dir.path().to_path_buf()));
    rt.round(&s);
    let st = rt.stats(&s);
    assert_eq!(st.loaded, 3, "the checkpoints were loaded");
    assert_eq!(st.resets, 0, "applied, not rebuilt");
    for (name, query) in [
        ("reach", REACH),
        ("reach0", REACH_ZERO),
        ("teams", TEAM_SIZES),
    ] {
        assert_eq!(
            read(&rt, &s, name, None).unwrap(),
            oracle(&s, query, None),
            "{name}"
        );
    }
    upd(&s, "DELETE DATA { :a foaf:knows :b }");
    rt.round(&s);
    for (name, query) in [("reach", REACH), ("reach0", REACH_ZERO)] {
        assert_eq!(
            read(&rt, &s, name, None).unwrap(),
            oracle(&s, query, None),
            "{name}"
        );
    }
    rt.close(&s);
    assert_eq!(checkpoint_format(dir.path(), "reach"), 2);
}

/// A checkpoint of the other known format, or of an unknown one, is not loaded into a
/// view: the view is built from the data and the file is left until a checkpoint of the
/// view's own format replaces a known one.
#[test]
fn a_fixed_point_view_refuses_other_formats() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = persistent(dir.path(), true);
        load(&s);
        upd(&s, "INSERT DATA { :a foaf:knows :b . :b foaf:knows :a }");
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.put(&s, "reach", ViewDef::table(q(REACH))).unwrap();
        rt.put(&s, "teams", ViewDef::table(q(TEAM_SIZES))).unwrap();
        rt.round(&s);
        rt.close(&s);
    }
    // the path view's file says format 1 and the plain view's format 2, and a third
    // run of each says a format no release writes
    for (name, format) in [("reach", 1u32), ("teams", 2u32)] {
        let files = super::persist::list(&dir.path().join(format!("views/{name}/main")));
        let mut b = std::fs::read(&files[0].1).unwrap();
        b[8..12].copy_from_slice(&format.to_le_bytes());
        std::fs::write(&files[0].1, &b).unwrap();
    }
    {
        let s = persistent(dir.path(), true);
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.round(&s);
        assert_eq!(
            rt.stats(&s).loaded,
            0,
            "neither view loads the other format"
        );
        assert_eq!(
            read(&rt, &s, "reach", None).unwrap(),
            oracle(&s, REACH, None)
        );
        assert_eq!(
            read(&rt, &s, "teams", None).unwrap(),
            oracle(&s, TEAM_SIZES, None)
        );
        upd(&s, "INSERT DATA { :c foaf:knows :a }");
        rt.round(&s);
        rt.close(&s);
    }
    // a checkpoint of the view's own format replaced the file of the other
    assert_eq!(checkpoint_format(dir.path(), "reach"), 2);
    assert_eq!(checkpoint_format(dir.path(), "teams"), 1);
    let files = super::persist::list(&dir.path().join("views/reach/main"));
    let mut b = std::fs::read(&files[0].1).unwrap();
    b[8..12].copy_from_slice(&3u32.to_le_bytes());
    std::fs::write(&files[0].1, &b).unwrap();
    assert!(matches!(
        super::persist::decode_as(super::persist::VIEW_FIXPOINT, &b),
        Err(sparkles_core::Error::Unsupported(_))
    ));
    let s = persistent(dir.path(), true);
    let rt = runtime(&s, Some(dir.path().to_path_buf()));
    rt.round(&s);
    assert_eq!(rt.stats(&s).loaded, 1, "only the plain view loads");
    assert_eq!(
        read(&rt, &s, "reach", None).unwrap(),
        oracle(&s, REACH, None)
    );
    assert!(files[0].1.exists(), "the unknown file is left in place");
}

/// A7: with the change log off, the view is rebuilt after a restart.
#[test]
fn a7_without_the_change_log_the_view_is_rebuilt() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = persistent(dir.path(), false);
        load(&s);
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.put(&s, "team-sizes", ViewDef::table(q(TEAM_SIZES)))
            .unwrap();
        rt.round(&s);
        rt.close(&s);
    }
    {
        let s = persistent(dir.path(), false);
        upd(&s, "INSERT DATA { :d org:memberOf :t2 }");
        // a compaction leaves no history to diff the states with
        s.compact().unwrap();
    }
    let s = persistent(dir.path(), false);
    let rt = runtime(&s, Some(dir.path().to_path_buf()));
    assert_eq!(rt.get(&s, "team-sizes").unwrap().state, ViewState::Building);
    rt.round(&s);
    assert_eq!(rt.stats(&s).resets, 1, "rebuilt");
    assert_eq!(read(&rt, &s, "team-sizes", None).unwrap(), ["t1 2", "t2 2"]);
}

struct Reports;

impl Host for Reports {
    fn access(&self, principal: Option<&str>) -> sparkles_core::Result<Option<Arc<GraphAccess>>> {
        match principal {
            Some("reports") | None => Ok(None),
            Some(p) => Err(sparkles_core::Error::NotFound(format!("no principal {p}"))),
        }
    }
    fn stored_query(&self, _: &str) -> sparkles_core::Result<String> {
        Err(sparkles_core::Error::NotFound("none".into()))
    }
}

/// A8: a caller who cannot read the default graph cannot read a view of it.
#[test]
fn a8_view_access_is_refused_to_narrower_callers() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    rt.set_host(Arc::new(Reports));
    let mut def = ViewDef::table(q(TEAM_SIZES));
    def.principal = Some("reports".into());
    rt.put(&s, "team-sizes", def).unwrap();
    rt.round(&s);
    let narrow = Arc::new(GraphAccess::graphs(
        Graphs::Only(GraphRule::new(["http://ex/g1"], &[])),
        Graphs::none(),
    ));
    let e = read(&rt, &s, "team-sizes", Some(&narrow)).unwrap_err();
    assert!(
        e.to_string().contains("view-access") || format!("{e:?}").contains("view-access"),
        "{e:?}"
    );
    let all = Arc::new(GraphAccess::all());
    assert_eq!(
        read(&rt, &s, "team-sizes", Some(&all)).unwrap(),
        ["t1 2", "t2 1"]
    );
    // an unknown principal is refused at definition
    let mut def = ViewDef::table(q(TEAM_SIZES));
    def.principal = Some("nobody".into());
    assert!(rt.put(&s, "other", def).is_err());
}

fn hiding(pred: &str, classes: Option<Vec<String>>) -> Arc<GraphAccess> {
    let protection = Protection {
        name: "hide".into(),
        predicates: Some(vec![pred.into()]),
        classes,
        subclasses: false,
        graphs: None,
        pattern: None,
        prefixes: Default::default(),
        hide_inferences: false,
    };
    Arc::new(GraphAccess::with_triples(
        Graphs::All,
        Graphs::All,
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(protection),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller::default(),
            limits: Limits::default(),
        },
    ))
}

/// A9: subscribers with different protections get the diffs of their own masked
/// snapshots, for protections by predicate and protections that depend on the data.
#[test]
fn a9_live_queries_follow_their_protections() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    upd(&s, "INSERT DATA { :a a :Secret }");
    let rt = runtime(&s, None);
    let query = "SELECT ?p ?a WHERE { ?p org:memberOf ?t OPTIONAL { ?p :age ?a } }";
    let by_pred = hiding("http://ex/age", None);
    let by_class = hiding("http://ex/age", Some(vec!["http://ex/Secret".into()]));
    let subs: Vec<(Option<Arc<GraphAccess>>, _)> = [None, Some(by_pred), Some(by_class)]
        .into_iter()
        .map(|a| {
            let l = rt
                .live(&s, &q(query), a.clone(), &LiveOptions::default())
                .unwrap();
            (a, l)
        })
        .collect();
    assert_eq!(rt.stats(&s).circuits, 3);
    let mut state: Vec<Vec<String>> = Vec::new();
    for (a, l) in &subs {
        let (_, rows) = live_rows(&l.try_next().unwrap());
        assert_eq!(rows, expand(&oracle(&s, query, a.clone())));
        state.push(rows);
    }
    for u in [
        "INSERT DATA { :d org:memberOf :t2 . :d :age 20 }",
        "INSERT DATA { :b a :Secret }",
        "DELETE DATA { :a a :Secret }",
        "DELETE DATA { :c :age 50 }",
    ] {
        upd(&s, u);
        rt.round(&s);
        for (i, (a, l)) in subs.iter().enumerate() {
            while let Some(e) = l.try_next() {
                apply(&mut state[i], &e);
            }
            state[i].sort();
            assert_eq!(
                state[i],
                expand(&oracle(&s, query, a.clone())),
                "{u}, subscriber {i}"
            );
        }
    }
}

fn expand(rows: &[String]) -> Vec<String> {
    rows.to_vec()
}

fn apply(state: &mut Vec<String>, e: &LiveEvent) {
    let one = |r: &super::live::LiveRow| r.terms.iter().map(show).collect::<Vec<_>>().join(" ");
    match e {
        LiveEvent::Snapshot { rows, .. } => {
            state.clear();
            for r in rows.iter() {
                for _ in 0..r.count {
                    state.push(one(r));
                }
            }
        }
        LiveEvent::Diff { removed, added, .. } => {
            for r in removed.iter() {
                for _ in 0..r.count {
                    let i = state
                        .iter()
                        .position(|x| *x == one(r))
                        .expect("a removed row is held");
                    state.remove(i);
                }
            }
            for r in added.iter() {
                for _ in 0..r.count {
                    state.push(one(r));
                }
            }
        }
        other => panic!("{other:?}"),
    }
}

/// A10: a path with `+` is a fixed-point operator, a path with `?` a `recompute` node,
/// and `NOW()` is refused.
#[test]
fn a10_paths_are_maintained_and_now_is_refused() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let info = rt
        .put(
            &s,
            "reach",
            ViewDef::table(q("SELECT ?p ?q WHERE { ?p foaf:knows+ ?q }")),
        )
        .unwrap();
    let plan = serde_json::to_string(&info.plan).unwrap();
    assert!(
        plan.contains("FixedPoint") && !plan.contains("recompute"),
        "{plan}"
    );
    let info = rt
        .put(
            &s,
            "maybe",
            ViewDef::table(q("SELECT ?p ?q WHERE { ?p foaf:knows? ?q }")),
        )
        .unwrap();
    let plan = serde_json::to_string(&info.plan).unwrap();
    assert!(plan.contains("recompute"), "{plan}");
    let e = rt
        .put(
            &s,
            "now",
            ViewDef::table(q("SELECT ?p (NOW() AS ?t) WHERE { ?p org:memberOf ?x }")),
        )
        .unwrap_err();
    assert!(
        format!("{e:?}").contains("not-incremental") && e.to_string().contains("NOW"),
        "{e:?}"
    );
}

/// A14: a window of one row sends a diff only when the first team changes.
#[test]
fn a14_a_window_changes_only_with_its_rows() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let query = "SELECT ?team (COUNT(?p) AS ?n) WHERE { ?p org:memberOf ?team } GROUP BY ?team ORDER BY DESC(?n) LIMIT 1";
    let live = rt
        .live(&s, &q(query), None, &LiveOptions::default())
        .unwrap();
    assert_eq!(live_rows(&live.try_next().unwrap()).1, ["t1 2"]);
    upd(&s, "INSERT DATA { :d org:memberOf :t2 }");
    rt.round(&s);
    // t2 has 2 as well; the first row may stay t1 or change by the tie order
    let _ = live.try_next();
    upd(&s, "INSERT DATA { :x foaf:name \"x\" }");
    rt.round(&s);
    assert!(live.try_next().is_none());
    upd(&s, "INSERT DATA { :e org:memberOf :t2 }");
    rt.round(&s);
    let mut state = Vec::new();
    apply(
        &mut state,
        &LiveEvent::Snapshot {
            commit: 0,
            vars: Arc::from(Vec::new()),
            rows: Arc::from(Vec::new()),
            value: None,
            reset: false,
        },
    );
    let e = live.try_next().expect("the first team changed");
    let (_, added) = live_rows(&e);
    assert_eq!(added, ["t2 3"]);
}

/// A15: a live query resumed after a commit receives the diff since it, from the
/// history of a running circuit or by evaluating the query before the changes, and a
/// reset when the changes are not known.
#[test]
fn a15_resume_sends_the_diff_or_a_reset() {
    let dir = tempfile::tempdir().unwrap();
    let s = persistent(dir.path(), true);
    load(&s);
    let rt = runtime(&s, None);
    let start = s.snapshot().commit;
    let running = rt
        .live(&s, &q(TEAM_SIZES), None, &LiveOptions::default())
        .unwrap();
    for u in [
        "INSERT DATA { :d org:memberOf :t2 }",
        "INSERT DATA { :x foaf:name \"x\" }",
        "INSERT DATA { :e org:memberOf :t3 }",
    ] {
        upd(&s, u);
        rt.round(&s);
    }
    let resumed = rt
        .live(
            &s,
            &q(TEAM_SIZES),
            None,
            &LiveOptions {
                after: Some(start),
                ..Default::default()
            },
        )
        .unwrap();
    let e = resumed.try_next().unwrap();
    assert!(
        matches!(e, LiveEvent::Diff { from, .. } if from == start),
        "{e:?}"
    );
    assert_eq!(
        live_rows(&e),
        (vec!["t2 1".into()], vec!["t2 2".into(), "t3 1".into()])
    );
    drop(resumed);
    drop(running);
    rt.round(&s);
    // without a running circuit: the query evaluated before the changes
    let resumed = rt
        .live(
            &s,
            &q(TEAM_SIZES),
            None,
            &LiveOptions {
                after: Some(start),
                ..Default::default()
            },
        )
        .unwrap();
    let e = resumed.try_next().unwrap();
    assert_eq!(
        live_rows(&e),
        (vec!["t2 1".into()], vec!["t2 2".into(), "t3 1".into()])
    );
    drop(resumed);
    // without the change log and after a compaction the changes are not known: a reset
    let dir = tempfile::tempdir().unwrap();
    let m = persistent(dir.path(), false);
    load(&m);
    let start = m.snapshot().commit;
    upd(&m, "INSERT DATA { :d org:memberOf :t2 }");
    m.compact().unwrap();
    let rt = runtime(&m, None);
    let l = rt
        .live(
            &m,
            &q(TEAM_SIZES),
            None,
            &LiveOptions {
                after: Some(start),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(matches!(
        l.try_next().unwrap(),
        LiveEvent::Snapshot { reset: true, .. }
    ));
}

/// ASK streams its value only when it changes.
#[test]
fn ask_streams_value_changes() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let l = rt
        .live(
            &s,
            &q("ASK { ?p :left true }"),
            None,
            &LiveOptions::default(),
        )
        .unwrap();
    assert!(matches!(
        l.try_next().unwrap(),
        LiveEvent::Snapshot {
            value: Some(false),
            ..
        }
    ));
    upd(&s, "INSERT DATA { :a :left true }");
    rt.round(&s);
    assert!(matches!(
        l.try_next().unwrap(),
        LiveEvent::Value { value: true, .. }
    ));
    let checkpoint = s.snapshot().commit;
    upd(&s, "INSERT DATA { :b :left true }");
    rt.round(&s);
    assert!(l.try_next().is_none());
    let resumed = rt
        .live(
            &s,
            &q("ASK { ?p :left true }"),
            None,
            &LiveOptions {
                after: Some(checkpoint),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(resumed.try_next().is_none());
    upd(&s, "DELETE DATA { :a :left true . :b :left true }");
    rt.round(&s);
    assert!(matches!(
        resumed.try_next(),
        Some(LiveEvent::Value { from, value: false, .. }) if from == checkpoint
    ));
}

/// The limits of live queries.
#[test]
fn live_limits_hold() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = Runtime::open(
        None,
        s.dataset_id(),
        RuntimeOptions {
            max_live: 3,
            max_live_per_principal: 2,
            ..Default::default()
        },
    );
    rt.set_host(Arc::new(OpenHost));
    let o = LiveOptions {
        principal: Some("u".into()),
        ..Default::default()
    };
    let a = rt.live(&s, &q(TEAM_SIZES), None, &o).unwrap();
    let _b = rt.live(&s, &q(TEAM_SIZES), None, &o).unwrap();
    assert!(rt.live(&s, &q(TEAM_SIZES), None, &o).is_err());
    let _c = rt
        .live(&s, &q(TEAM_SIZES), None, &LiveOptions::default())
        .unwrap();
    assert!(
        rt.live(&s, &q(TEAM_SIZES), None, &LiveOptions::default())
            .is_err()
    );
    drop(a);
    assert!(rt.live(&s, &q(TEAM_SIZES), None, &o).is_ok());
}

/// A checkpoint of an unknown format is refused and left in place, and the view is
/// built from the data; a `view.json` of a newer format refuses changes to the views.
#[test]
fn unknown_formats_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let s = persistent(dir.path(), true);
    load(&s);
    {
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.put(&s, "team-sizes", ViewDef::table(q(TEAM_SIZES)))
            .unwrap();
        rt.round(&s);
        rt.close(&s);
    }
    let state = dir.path().join("views/team-sizes/main");
    let files = super::persist::list(&state);
    assert_eq!(files.len(), 1);
    let mut bytes = std::fs::read(&files[0].1).unwrap();
    assert!(super::persist::decode(&bytes).is_ok());
    bytes[8..12].copy_from_slice(&99u32.to_le_bytes());
    std::fs::write(&files[0].1, &bytes).unwrap();
    assert!(matches!(
        super::persist::decode(&bytes),
        Err(sparkles_core::Error::Unsupported(_))
    ));
    let rt = runtime(&s, Some(dir.path().to_path_buf()));
    rt.round(&s);
    assert_eq!(read(&rt, &s, "team-sizes", None).unwrap(), ["t1 2", "t2 1"]);
    assert!(files[0].1.exists(), "the unknown file is left in place");
    rt.close(&s);
    drop(rt);
    // a newer view.json
    let file = dir.path().join("views/team-sizes/view.json");
    let mut v: serde_json::Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    v["format"] = 4.into();
    std::fs::write(&file, serde_json::to_vec(&v).unwrap()).unwrap();
    let rt = runtime(&s, Some(dir.path().to_path_buf()));
    let e = rt
        .put(&s, "other", ViewDef::table(q(TEAM_SIZES)))
        .unwrap_err();
    assert!(matches!(e, sparkles_core::Error::Unsupported(_)), "{e:?}");
    // Extended options select format 3
    let mut def = ViewDef::table(q(TEAM_SIZES));
    def.keep_commits = 3;
    assert!(def.check().is_ok());
    let e = serde_json::from_str::<ViewDef>(r#"{"query":"x","colour":"red"}"#);
    assert!(e.is_err(), "unknown members are refused");
}

/// The worker thread runs rounds after commits, and reads wait for the view.
#[test]
fn the_worker_follows_commits() {
    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    load(&s);
    let rt = runtime(&s, None);
    let weak = Arc::downgrade(&s);
    let h = rt
        .spawn_worker("views".into(), s.subscribe_commits(), move || {
            weak.upgrade()
        })
        .unwrap();
    rt.put(&s, "team-sizes", ViewDef::table(q(TEAM_SIZES)))
        .unwrap();
    let live = rt
        .live(&s, &q(TEAM_SIZES), None, &LiveOptions::default())
        .unwrap();
    let _ = live.next_timeout(Duration::from_secs(5)).expect("snapshot");
    upd(&s, "INSERT DATA { :d org:memberOf :t2 }");
    assert_eq!(read(&rt, &s, "team-sizes", None).unwrap(), ["t1 2", "t2 2"]);
    let e = live.next_timeout(Duration::from_secs(5)).expect("diff");
    assert!(matches!(e, LiveEvent::Diff { .. }));
    rt.close(&s);
    drop(rt);
    drop(live);
    h.join().unwrap();
}

/// Closing must fence store acquisition as well as a round already evaluating.
#[test]
fn close_waits_for_worker_store_acquisition() {
    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    let rt = runtime(&s, None);
    let worker_store = s.clone();
    let (entered_tx, entered) = std::sync::mpsc::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let release_rx = parking_lot::Mutex::new(release_rx);
    let worker = rt
        .spawn_worker("acquire".into(), s.subscribe_commits(), move || {
            entered_tx.send(()).unwrap();
            release_rx
                .lock()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
            Some(worker_store.clone())
        })
        .unwrap();
    entered.recv_timeout(Duration::from_secs(10)).unwrap();
    let closer_rt = rt.clone();
    let (closed_tx, closed) = std::sync::mpsc::channel();
    let closer = std::thread::spawn(move || {
        closer_rt.close(&s);
        closed_tx.send(()).unwrap();
    });
    let early = closed.recv_timeout(Duration::from_millis(100));
    release.send(()).unwrap();
    closer.join().unwrap();
    worker.join().unwrap();
    assert!(
        matches!(early, Err(std::sync::mpsc::RecvTimeoutError::Timeout)),
        "close returned while the worker could still acquire the store"
    );
    assert!(rt.is_closed());
}

/// The store wrapper may close its runtime when the worker releases it.
#[test]
fn a_worker_store_destructor_can_close_its_runtime() {
    struct ClosingStore {
        store: Arc<Store>,
        rt: Arc<Runtime>,
    }
    impl std::ops::Deref for ClosingStore {
        type Target = Store;
        fn deref(&self) -> &Store {
            &self.store
        }
    }
    impl Drop for ClosingStore {
        fn drop(&mut self) {
            self.rt.close(&self.store);
        }
    }
    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    let rt = runtime(&s, None);
    let worker_rt = rt.clone();
    let worker = rt
        .spawn_worker("close-self".into(), s.subscribe_commits(), move || {
            Some(ClosingStore {
                store: s.clone(),
                rt: worker_rt.clone(),
            })
        })
        .unwrap();
    worker.join().unwrap();
    assert!(rt.is_closed());
}

/// A host's deferred close must finish even when its callback then panics.
#[test]
fn a_panicking_round_finishes_its_deferred_close() {
    struct ClosingHost {
        rt: std::sync::Weak<Runtime>,
        store: Arc<Store>,
    }
    impl Host for ClosingHost {
        fn access(&self, _: Option<&str>) -> sparkles_core::Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> sparkles_core::Result<String> {
            unreachable!()
        }
        fn inference(&self) -> Option<super::inference::Inference> {
            self.rt.upgrade().unwrap().close(&self.store);
            panic!("worker fault after requesting close");
        }
    }
    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    let rt = runtime(&s, None);
    rt.set_host(Arc::new(ClosingHost {
        rt: Arc::downgrade(&rt),
        store: s.clone(),
    }));
    let worker = rt
        .spawn_worker("close-panic".into(), s.subscribe_commits(), move || {
            Some(s.clone())
        })
        .unwrap();
    assert!(worker.join().is_err());
    assert!(rt.is_closed());
}

/// `SERVICE view:read` reads a view's rows inside a query, with its commit, and a
/// query without views or naming an unknown column fails.
#[test]
fn service_view_read_reads_rows() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    rt.put(&s, "team-sizes", ViewDef::table(q(TEAM_SIZES)))
        .unwrap();
    rt.round(&s);
    let text = q(
        "PREFIX view: <urn:x-sparkles:view#> SELECT ?team ?n ?c WHERE { \
                  SERVICE view:read { [] view:name \"team-sizes\" ; view:bind ?team, ?n ; view:commit ?c } \
                  FILTER(?n > 1) }",
    );
    let o = QueryOptions {
        views: Some(rt.clone()),
        ..Default::default()
    };
    let r = sparql::query(s.snapshot(), &text, &o).unwrap();
    let rows = r.test_application_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(show(&rows[0][0]), "t1");
    assert_eq!(show(&rows[0][2]), s.snapshot().commit.to_string());
    assert!(sparql::query(s.snapshot(), &text, &QueryOptions::default()).is_err());
    let bad = q("PREFIX view: <urn:x-sparkles:view#> SELECT * WHERE { \
                 SERVICE view:read { [] view:name \"team-sizes\" ; view:bind ?nope } }");
    assert!(sparql::query(s.snapshot(), &bad, &o).is_err());
}

/// `SERVICE view:read` returns an ordered window's rows in the window's order, and two
/// rows with the same projected terms stay two rows at their own places.
#[test]
fn service_view_read_keeps_a_window_in_order() {
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "INSERT DATA { :p1 :name \"x\" ; :age 40 . :p2 :name \"y\" ; :age 30 . \
         :p3 :name \"x\" ; :age 20 . :p4 :name \"z\" ; :age 10 }",
    );
    let rt = runtime(&s, None);
    let def = "SELECT ?name WHERE { ?p :name ?name ; :age ?age } ORDER BY DESC(?age) LIMIT 3";
    rt.put(&s, "oldest", ViewDef::table(q(def))).unwrap();
    rt.round(&s);
    let text = q("PREFIX view: <urn:x-sparkles:view#> SELECT ?name WHERE { \
                  SERVICE view:read { [] view:name \"oldest\" ; view:bind ?name } }");
    let o = QueryOptions {
        views: Some(rt.clone()),
        ..Default::default()
    };
    let read = |s: &Store| -> Vec<String> {
        let r = sparql::query(s.snapshot(), &text, &o).unwrap();
        r.test_application_rows()
            .iter()
            .map(|r| show(&r[0]))
            .collect()
    };
    assert_eq!(read(&s), ["x", "y", "x"]);
    upd(&s, "INSERT DATA { :p5 :name \"w\" ; :age 35 }");
    rt.round(&s);
    assert_eq!(read(&s), ["x", "w", "y"]);
}

struct Fixed(Vec<String>);

impl sparkles_core::access::GuardDecision for Fixed {
    fn exempt(&self, _: &Arc<sparkles_core::store::Snapshot>) -> Vec<String> {
        self.0.clone()
    }
}

/// Guards that a request decides keep their graphs out of circuits, so two readers
/// whose deciders differ share one circuit and neither reads the guarded graph.
#[test]
fn guarded_graphs_stay_out_of_circuits() {
    use sparkles_core::access::Decider;
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    upd(&s, "INSERT DATA { GRAPH :r1 { :x :secret 1 } }");
    let guarded = |exempt: Vec<String>| {
        Arc::new(GraphAccess::graphs(
            Graphs::All.guarded_by("http://ex/r*", Decider(Arc::new(Fixed(exempt)))),
            Graphs::none(),
        ))
    };
    let allow = guarded(vec!["http://ex/r1".into()]);
    let deny = guarded(Vec::new());
    assert_eq!(
        super::runtime::access_fingerprint(Some(&allow)),
        super::runtime::access_fingerprint(Some(&deny))
    );
    let rt = runtime(&s, None);
    let query = q("SELECT ?s WHERE { GRAPH ?g { ?s :secret ?o } }");
    for a in [allow, deny] {
        let l = rt
            .live(&s, &query, Some(a), &LiveOptions::default())
            .unwrap();
        assert_eq!(live_rows(&l.try_next().unwrap()).1, Vec::<String>::new());
        upd(&s, "INSERT DATA { GRAPH :r1 { :y :secret 2 } }");
        rt.round(&s);
        assert!(l.try_next().is_none());
    }
}

/// A protection that depends on the data reacts to changes the query's patterns do
/// not name, and to changes in graphs the reader cannot read.
#[test]
fn data_dependent_protections_see_every_change() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let protection = Protection {
        name: "hide".into(),
        predicates: Some(vec!["http://ex/age".into()]),
        classes: Some(vec!["http://ex/Secret".into()]),
        subclasses: false,
        graphs: None,
        pattern: None,
        prefixes: Default::default(),
        hide_inferences: false,
    };
    let access = Arc::new(GraphAccess::with_triples(
        Graphs::Only(GraphRule::new(["default"], &[])),
        Graphs::none(),
        TripleRules {
            rules: vec![Rule {
                protection: Arc::new(protection),
                read: Graphs::none(),
                write: Graphs::none(),
            }],
            caller: Caller::default(),
            limits: Limits::default(),
        },
    ));
    let rt = runtime(&s, None);
    let query = "SELECT ?p ?a WHERE { ?p :age ?a }";
    let l = rt
        .live(&s, &q(query), Some(access.clone()), &LiveOptions::default())
        .unwrap();
    let mut state = Vec::new();
    apply(&mut state, &l.try_next().unwrap());
    for u in [
        "INSERT DATA { :a a :Secret }",
        "INSERT DATA { GRAPH :hidden { :b a :Secret } }",
        "DELETE DATA { :a a :Secret }",
    ] {
        upd(&s, u);
        rt.round(&s);
        while let Some(e) = l.try_next() {
            apply(&mut state, &e);
        }
        state.sort();
        assert_eq!(state, oracle(&s, query, Some(access.clone())), "{u}");
    }
}

/// A view read at a commit its circuit has passed gives the rows of that commit.
#[test]
fn a_view_reads_at_the_query_commit() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    rt.put(&s, "team-sizes", ViewDef::table(q(TEAM_SIZES)))
        .unwrap();
    rt.round(&s);
    let at = |snap: &Arc<sparkles_core::store::Snapshot>| {
        rt.read(&ViewRead {
            name: "team-sizes",
            at: snap.commit,
            snap: Some(snap),
            allow_stale: false,
            caller: None,
            deadline: None,
            aggregate_errors: None,
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: None,
        })
        .map(|r| (r.commit, rows_of(&r.rows)))
    };
    let first = s.snapshot();
    upd(&s, "INSERT DATA { :d org:memberOf :t2 }");
    rt.round(&s);
    // from the history
    assert_eq!(
        at(&first).unwrap(),
        (first.commit, vec!["t1 2".to_string(), "t2 1".into()])
    );
    // past the history: evaluated at the snapshot
    for i in 0..20 {
        upd(&s, &format!("INSERT DATA {{ :n{i} org:memberOf :t3 }}"));
        rt.round(&s);
    }
    assert_eq!(
        at(&first).unwrap(),
        (first.commit, vec!["t1 2".to_string(), "t2 1".into()])
    );
    // and without the snapshot it is refused
    let Err(e) = rt.read(&ViewRead {
        name: "team-sizes",
        at: first.commit,
        snap: None,
        allow_stale: false,
        caller: None,
        deadline: None,
        aggregate_errors: None,
        memory_parent: None,
        memory_pool: None,
        max_memory_bytes: None,
    }) else {
        panic!("a read past the history without the snapshot");
    };
    assert!(format!("{e:?}").contains("view-ahead"), "{e:?}");
}

/// A diff starts from the subscriber's previous event, past commits that left the
/// result alone.
#[test]
fn a_diff_starts_from_the_previous_event() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let l = rt
        .live(&s, &q(TEAM_SIZES), None, &LiveOptions::default())
        .unwrap();
    let LiveEvent::Snapshot { commit: first, .. } = l.try_next().unwrap() else {
        panic!("a snapshot first");
    };
    upd(&s, "INSERT DATA { :a :age 31 }");
    rt.round(&s);
    upd(
        &s,
        "DELETE DATA { :a org:memberOf :t1 } ; INSERT DATA { :a org:memberOf :t1 }",
    );
    rt.round(&s);
    upd(&s, "INSERT DATA { :d org:memberOf :t2 }");
    rt.round(&s);
    let e = l.try_next().unwrap();
    assert!(
        matches!(e, LiveEvent::Diff { from, .. } if from == first),
        "{e:?}"
    );
}

/// Closing a live query wakes a thread waiting for its next event.
#[test]
fn closing_wakes_a_waiting_reader() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let l = Arc::new(
        rt.live(&s, &q(TEAM_SIZES), None, &LiveOptions::default())
            .unwrap(),
    );
    l.try_next().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let l2 = l.clone();
    let t = std::thread::spawn(move || tx.send(l2.next().is_none()).unwrap());
    std::thread::sleep(Duration::from_millis(50));
    l.close();
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok(true));
    t.join().unwrap();
}

/// A queue that overflowed recovers with a reset while passes publish, without a
/// deadlock between the queue and the circuit.
#[test]
fn an_overflowed_queue_recovers_while_passes_run() {
    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    load(&s);
    let rt = runtime(&s, None);
    let l = Arc::new(
        rt.live(
            &s,
            &q("SELECT ?s ?o WHERE { ?s :n ?o }"),
            None,
            &LiveOptions::default(),
        )
        .unwrap(),
    );
    l.try_next().unwrap();
    let mut data = String::from("INSERT DATA { ");
    for i in 0..1500 {
        data.push_str(&format!(":s{i} :n {i} . "));
    }
    data.push('}');
    upd(&s, &data);
    rt.round(&s);
    let (tx, rx) = std::sync::mpsc::channel();
    let (s2, rt2) = (s.clone(), rt.clone());
    let writer = std::thread::spawn(move || {
        for i in 0..200 {
            upd(&s2, &format!("INSERT DATA {{ :w{i} :n {i} }}"));
            rt2.round(&s2);
        }
    });
    let l2 = l.clone();
    let reader = std::thread::spawn(move || {
        let mut resets = 0;
        while let Some(e) = l2.next_timeout(Duration::from_secs(2)) {
            if matches!(e, LiveEvent::Snapshot { reset: true, .. }) {
                resets += 1;
            }
        }
        tx.send(resets).unwrap();
    });
    let resets = rx
        .recv_timeout(Duration::from_secs(60))
        .expect("no deadlock");
    assert!(resets >= 1);
    writer.join().unwrap();
    reader.join().unwrap();
}

/// A host whose dataset's inference a test switches.
struct Inferring(parking_lot::Mutex<Option<super::Inference>>);

impl Host for Inferring {
    fn access(&self, _: Option<&str>) -> sparkles_core::Result<Option<Arc<GraphAccess>>> {
        Ok(None)
    }
    fn stored_query(&self, _: &str) -> sparkles_core::Result<String> {
        Err(sparkles_core::Error::NotFound("none".into()))
    }
    fn inference(&self) -> Option<super::Inference> {
        self.0.lock().clone()
    }
}

fn inferred_oracle(s: &Store, query: &str, inf: Option<&super::Inference>) -> Vec<String> {
    let r = sparql::query(
        s.snapshot(),
        &q(query),
        &QueryOptions {
            no_cache: true,
            rdfs: inf.and_then(|i| i.rdfs.clone()),
            default_graph_extra: inf
                .map(|i| i.default_graph_extra.clone())
                .unwrap_or_default(),
            ..Default::default()
        },
    )
    .expect("oracle");
    let rows: Vec<(Vec<Option<Term>>, i64)> = r
        .test_application_rows()
        .into_iter()
        .map(|r| (r, 1))
        .collect();
    rows_of(&rows)
}

/// Apply a live query's events to `rows`.
fn follow(l: &super::live::LiveQuery, rows: &mut Vec<String>) {
    while let Some(e) = l.try_next() {
        match &e {
            LiveEvent::Snapshot { .. } => *rows = live_rows(&e).1,
            LiveEvent::Diff { .. } => {
                let (removed, added) = live_rows(&e);
                for r in removed {
                    let i = rows.iter().position(|x| *x == r).expect("a removed row");
                    rows.remove(i);
                }
                rows.extend(added);
                rows.sort();
            }
            e => panic!("the live query ended: {e:?}"),
        }
    }
}

/// With RDFS on read or materialized inferences, a view and a live query evaluate the
/// whole query again with them, and turning them on and off switches the circuits
/// between the two modes without detaching the view or ending the live query.
#[test]
fn inference_compiles_and_tracks_schema_changes() {
    use sparkles_core::sparql::rdfs::{RdfsOnRead, SchemaSource};
    const PEOPLE: &str = "SELECT ?x WHERE { ?x a foaf:Person }";
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    upd(
        &s,
        "INSERT DATA { :Student rdfs:subClassOf foaf:Person . :a a :Student . :b a foaf:Person . \
         GRAPH <urn:x-sparkles:inferred> { :c a foaf:Person } }",
    );
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(Inferring(parking_lot::Mutex::new(None)));
    rt.set_host(host.clone());
    rt.put(&s, "people", ViewDef::table(q(PEOPLE))).unwrap();
    rt.put(&s, "sizes", ViewDef::table(q(TEAM_SIZES))).unwrap();
    rt.round(&s);
    let l = rt
        .live(&s, &q(PEOPLE), None, &LiveOptions::default())
        .unwrap();
    let mut live = Vec::new();
    let check = |live: &mut Vec<String>, inf: Option<&super::Inference>| {
        rt.round(&s);
        assert_eq!(
            read(&rt, &s, "people", None).unwrap(),
            inferred_oracle(&s, PEOPLE, inf)
        );
        assert_eq!(
            read(&rt, &s, "sizes", None).unwrap(),
            inferred_oracle(&s, TEAM_SIZES, inf)
        );
        follow(&l, live);
        assert_eq!(*live, inferred_oracle(&s, PEOPLE, inf));
    };
    check(&mut live, None);
    assert_eq!(live, ["b"]);
    let mode = |name: &str| {
        let v = rt.get(&s, name).unwrap();
        (v.evaluation, v.evaluation_reason)
    };
    assert_eq!(mode("people"), (Some(super::Mode::Incremental), None));

    let rdfs = super::Inference::new(
        Some(Arc::new(RdfsOnRead::new(SchemaSource::Graph(None)))),
        Vec::new(),
    );
    *host.0.lock() = rdfs.clone();
    check(&mut live, rdfs.as_ref());
    let metadata = serde_json::to_string(&rt.get(&s, "people").unwrap().plan.unwrap()).unwrap();
    assert!(!metadata.contains("Student"), "{metadata}");
    assert_eq!(live, ["a", "b"]);
    assert_eq!(mode("people"), (Some(super::Mode::Incremental), None));
    upd(&s, "INSERT DATA { :d a :Student }");
    check(&mut live, rdfs.as_ref());
    upd(&s, "DELETE DATA { :Student rdfs:subClassOf foaf:Person }");
    check(&mut live, rdfs.as_ref());
    assert_eq!(live, ["b"]);

    let both = super::Inference::new(
        rdfs.as_ref().and_then(|i| i.rdfs.clone()),
        vec!["urn:x-sparkles:inferred".into()],
    );
    *host.0.lock() = both.clone();
    check(&mut live, both.as_ref());
    assert_eq!(live, ["b", "c"]);
    upd(&s, "INSERT DATA { :Student rdfs:subClassOf foaf:Person }");
    check(&mut live, both.as_ref());
    assert_eq!(live, ["a", "b", "c", "d"]);

    *host.0.lock() = None;
    check(&mut live, None);
    assert_eq!(live, ["b"]);
    assert_eq!(mode("people"), (Some(super::Mode::Incremental), None));
    upd(&s, "INSERT DATA { :e a foaf:Person }");
    check(&mut live, None);
    assert_eq!(live, ["b", "e"]);
}

/// A live query resumed at the commit of a switch of the inference gets the whole
/// result, since the switch changed the rows without a commit.
#[test]
fn a_resume_across_a_switch_resets() {
    use sparkles_core::sparql::rdfs::{RdfsOnRead, SchemaSource};
    const PEOPLE: &str = "SELECT ?x WHERE { ?x a foaf:Person }";
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "INSERT DATA { :Student rdfs:subClassOf foaf:Person . :a a :Student . :b a foaf:Person }",
    );
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(Inferring(parking_lot::Mutex::new(None)));
    rt.set_host(host.clone());
    let l = rt
        .live(&s, &q(PEOPLE), None, &LiveOptions::default())
        .unwrap();
    let Some(LiveEvent::Snapshot { commit, .. }) = l.try_next() else {
        panic!("a snapshot first");
    };
    *host.0.lock() = super::Inference::new(
        Some(Arc::new(RdfsOnRead::new(SchemaSource::Graph(None)))),
        Vec::new(),
    );
    rt.round(&s);
    let again = rt
        .live(
            &s,
            &q(PEOPLE),
            None,
            &LiveOptions {
                after: Some(commit),
                ..Default::default()
            },
        )
        .unwrap();
    let e = again.try_next().unwrap();
    assert!(
        matches!(e, LiveEvent::Snapshot { reset: true, .. }),
        "{e:?}"
    );
    assert_eq!(live_rows(&e).1, ["a", "b"]);
    drop(l);
}

fn rdfs_graph() -> Option<super::Inference> {
    use sparkles_core::sparql::rdfs::{RdfsOnRead, SchemaSource};
    super::Inference::new(
        Some(Arc::new(RdfsOnRead::new(SchemaSource::Graph(None)))),
        Vec::new(),
    )
}

/// A live query resumed at a commit before a switch gets the whole result even when its
/// circuit was collected and created again after the switch.
#[test]
fn a_resume_after_collection_resets() {
    const PEOPLE: &str = "SELECT ?x WHERE { ?x a foaf:Person }";
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "INSERT DATA { :Student rdfs:subClassOf foaf:Person . :a a :Student . :b a foaf:Person }",
    );
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(Inferring(parking_lot::Mutex::new(None)));
    rt.set_host(host.clone());
    let l = rt
        .live(&s, &q(PEOPLE), None, &LiveOptions::default())
        .unwrap();
    let Some(LiveEvent::Snapshot { commit, .. }) = l.try_next() else {
        panic!("a snapshot first");
    };
    drop(l);
    rt.round(&s);
    *host.0.lock() = rdfs_graph();
    rt.round(&s);
    let again = rt
        .live(
            &s,
            &q(PEOPLE),
            None,
            &LiveOptions {
                after: Some(commit),
                ..Default::default()
            },
        )
        .unwrap();
    let e = again.try_next().unwrap();
    assert!(
        matches!(e, LiveEvent::Snapshot { reset: true, .. }),
        "{e:?}"
    );
    assert_eq!(live_rows(&e).1, ["a", "b"]);
}

/// A view read back to the commit of a switch, after it moved on, has the rows of the
/// new mode.
#[test]
fn a_read_back_after_a_switch_uses_the_new_mode() {
    const PEOPLE: &str = "SELECT ?x WHERE { ?x a foaf:Person }";
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "INSERT DATA { :Student rdfs:subClassOf foaf:Person . :a a :Student . :b a foaf:Person }",
    );
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(Inferring(parking_lot::Mutex::new(None)));
    rt.set_host(host.clone());
    rt.put(&s, "people", ViewDef::table(q(PEOPLE))).unwrap();
    rt.round(&s);
    *host.0.lock() = rdfs_graph();
    rt.round(&s);
    let at = s.snapshot();
    upd(&s, "INSERT DATA { :c a foaf:Person }");
    rt.round(&s);
    let r = rt
        .read(&ViewRead {
            name: "people",
            at: at.commit,
            snap: Some(&at),
            allow_stale: false,
            caller: None,
            deadline: None,
            aggregate_errors: None,
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: None,
        })
        .unwrap();
    assert_eq!(rows_of(&r.rows), ["a", "b"]);
}

/// The evaluation after a switch ends the live queries whose budget the new state
/// passes.
#[test]
fn a_switch_rebuild_enforces_live_budgets() {
    const PEOPLE: &str = "SELECT ?x WHERE { ?x a foaf:Person }";
    let s = Store::in_memory(StoreOptions::default());
    let mut data = String::from("INSERT DATA { GRAPH <urn:x-sparkles:inferred> { ");
    for i in 0..2000 {
        data.push_str(&format!(":p{i} a foaf:Person . "));
    }
    data.push_str("} }");
    upd(&s, &data);
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(Inferring(parking_lot::Mutex::new(None)));
    rt.set_host(host.clone());
    rt.put(&s, "people", ViewDef::table(q(PEOPLE))).unwrap();
    rt.round(&s);
    let l = rt
        .live(
            &s,
            &q(PEOPLE),
            None,
            &LiveOptions {
                max_memory_bytes: Some(16 * 1024),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(matches!(l.try_next(), Some(LiveEvent::Snapshot { .. })));
    *host.0.lock() = super::Inference::new(None, vec!["urn:x-sparkles:inferred".into()]);
    rt.round(&s);
    let e = l.try_next();
    assert!(
        matches!(&e, Some(LiveEvent::Error { code, .. }) if code == "over-budget"),
        "{e:?}"
    );
}

/// Switches of the inference from other threads while rounds run never leave a view
/// with rows of both modes.
#[test]
fn switches_racing_rounds_keep_views_exact() {
    const PEOPLE: &str = "SELECT ?x WHERE { ?x a foaf:Person }";
    let s = Arc::new(Store::in_memory(StoreOptions::default()));
    upd(
        &s,
        "INSERT DATA { :Student rdfs:subClassOf foaf:Person . :a a :Student . :b a foaf:Person }",
    );
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let host = Arc::new(Inferring(parking_lot::Mutex::new(None)));
    rt.set_host(host.clone());
    rt.put(&s, "people", ViewDef::table(q(PEOPLE))).unwrap();
    rt.round(&s);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let switcher = {
        let (rt, s, host, stop) = (rt.clone(), s.clone(), host.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut on = false;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                on = !on;
                *host.0.lock() = if on { rdfs_graph() } else { None };
                let _ = rt.get(&s, "people");
            }
        })
    };
    for i in 0..300 {
        upd(&s, &format!("INSERT DATA {{ :n{i} a foaf:Person }}"));
        rt.round(&s);
        let rows = rt.get(&s, "people").unwrap().rows;
        // at most every person once, whatever the mode
        assert!(rows <= i as u64 + 3, "{rows} rows after {i} commits");
    }
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    switcher.join().unwrap();
}

/// A circuit over inferred data skips a commit outside its footprint, and runs on a
/// change of a schema predicate or of the inferred graph.
#[test]
fn inferred_footprints_skip_unrelated_commits() {
    use sparkles_core::sparql::rdfs::{RdfsOnRead, SchemaSource};
    const PEOPLE: &str = "SELECT ?x WHERE { ?x a foaf:Person }";
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "INSERT DATA { :Student rdfs:subClassOf foaf:Person . :a a :Student }",
    );
    let rt = Runtime::open(None, s.dataset_id(), RuntimeOptions::default());
    let inf = super::Inference::new(
        Some(Arc::new(RdfsOnRead::new(SchemaSource::Graph(None)))),
        vec!["urn:x-sparkles:inferred".into()],
    );
    rt.set_host(Arc::new(Inferring(parking_lot::Mutex::new(inf.clone()))));
    rt.put(&s, "people", ViewDef::table(q(PEOPLE))).unwrap();
    rt.round(&s);
    let passes = |rt: &Runtime| {
        let v = rt.get(&s, "people").unwrap();
        (v.passes, v.skipped)
    };
    let (p0, k0) = passes(&rt);
    // unrelated: another predicate, a class outside the hierarchy
    upd(&s, "INSERT DATA { :z :knows :y . :t a :Teacher }");
    rt.round(&s);
    assert_eq!(passes(&rt), (p0, k0 + 1));
    // a schema change runs the pass, and brings :t in
    upd(
        &s,
        "INSERT DATA { :Teacher rdfs:subClassOf :Staff . :Staff rdfs:subClassOf foaf:Person }",
    );
    rt.round(&s);
    assert_eq!(passes(&rt), (p0 + 1, k0 + 1));
    assert_eq!(read(&rt, &s, "people", None).unwrap(), ["a", "t"]);
    // a subclass of the new hierarchy is in the footprint now
    upd(&s, "INSERT DATA { :u a :Staff }");
    rt.round(&s);
    assert_eq!(passes(&rt), (p0 + 2, k0 + 1));
    // the inferred graph counts as the default graph
    upd(
        &s,
        "INSERT DATA { GRAPH <urn:x-sparkles:inferred> { :v a foaf:Person } }",
    );
    rt.round(&s);
    assert_eq!(passes(&rt), (p0 + 3, k0 + 1));
    // another named graph does not
    upd(&s, "INSERT DATA { GRAPH :other { :w a foaf:Person } }");
    rt.round(&s);
    assert_eq!(passes(&rt), (p0 + 3, k0 + 2));
    assert_eq!(
        read(&rt, &s, "people", None).unwrap(),
        inferred_oracle(&s, PEOPLE, inf.as_ref())
    );
}

/// A view read back to an earlier commit keeps the view's own default graph, whatever
/// the reading query asks for.
#[test]
fn a_view_read_back_keeps_its_default_graph() {
    let s = Store::in_memory(StoreOptions::default());
    upd(&s, "INSERT DATA { :a :v 1 . GRAPH :g { :b :v 2 } }");
    let rt = runtime(&s, None);
    rt.put(&s, "v", ViewDef::table(q("SELECT ?s WHERE { ?s :v ?o }")))
        .unwrap();
    rt.round(&s);
    let first = s.snapshot();
    let mut union = (*first).clone();
    union.union_default_graph = !first.union_default_graph;
    let union = Arc::new(union);
    // more changes than the view's history keeps
    for i in 0..20 {
        upd(&s, &format!("INSERT DATA {{ :n{i} :v 1 }}"));
        rt.round(&s);
    }
    rt.round(&s);
    let r = rt
        .read(&ViewRead {
            name: "v",
            at: first.commit,
            snap: Some(&union),
            allow_stale: false,
            caller: None,
            deadline: None,
            aggregate_errors: None,
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: None,
        })
        .map(|r| rows_of(&r.rows));
    assert_eq!(r.ok(), Some(vec!["a".to_string()]));
}

/// An error that ends a stream survives the recovery of an overflowed queue.
#[test]
fn an_overflow_keeps_the_ending_error() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let l = rt
        .live(
            &s,
            &q("SELECT ?s ?o WHERE { ?s :n ?o }"),
            None,
            &LiveOptions {
                max_memory_bytes: Some(100_000),
                ..Default::default()
            },
        )
        .unwrap();
    l.try_next().unwrap();
    let mut data = String::from("INSERT DATA { ");
    for i in 0..5000 {
        data.push_str(&format!(":s{i} :n {i} . "));
    }
    data.push('}');
    upd(&s, &data);
    rt.round(&s);
    let mut last = None;
    while let Some(e) = l.try_next() {
        last = Some(e);
    }
    assert!(
        matches!(&last, Some(LiveEvent::Error { code, .. }) if code == "over-budget"),
        "{last:?}"
    );
}

/// Closing wakes every asynchronous reader.
#[test]
fn closing_wakes_every_async_reader() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let l = Arc::new(
        rt.live(&s, &q(TEAM_SIZES), None, &LiveOptions::default())
            .unwrap(),
    );
    l.try_next().unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    let l2 = l.clone();
    let t = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let both = rt.block_on(async {
            let a = tokio::spawn({
                let l = l2.clone();
                async move { l.recv().await.is_none() }
            });
            let b = tokio::spawn({
                let l = l2.clone();
                async move { l.recv().await.is_none() }
            });
            (a.await.unwrap(), b.await.unwrap())
        });
        tx.send(both).unwrap();
    });
    std::thread::sleep(Duration::from_millis(100));
    l.close();
    assert_eq!(rx.recv_timeout(Duration::from_secs(10)), Ok((true, true)));
    t.join().unwrap();
}

/// A `view.json` on disk with an option this release does not run, written by hand or
/// by another release at format 1, is checked when the views load: the view is
/// marked failed with `unsupported-option` and never runs, while the other views of
/// the dataset attach and run.
#[test]
fn unsupported_options_on_disk_do_not_run() {
    use super::views::{Maintenance, ViewMode};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let s = persistent(dir.path(), true);
    load(&s);
    let base = || ViewDef::table(q(TEAM_SIZES));
    let bad: Vec<(&str, ViewDef)> = vec![
        ("graph-mode", {
            let mut d = base();
            d.mode = Some(ViewMode::Graph);
            d
        }),
        ("graph-name", {
            let mut d = base();
            d.graph = Some("http://ex/g".into());
            d
        }),
        ("at-commit", {
            let mut d = base();
            d.maintenance = Maintenance::Commit;
            d
        }),
    ];
    for (name, def) in &bad {
        assert!(def.check().is_err(), "{name} is refused by put");
        // written as format 1, as an older or newer writer could leave it
        super::views::write(&root, name, def).unwrap();
        let bytes = std::fs::read(root.join("views").join(name).join("view.json")).unwrap();
        let v: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(v["format"], 1);
    }
    super::views::write(&root, "good", &base()).unwrap();
    let rt = runtime(&s, Some(root.clone()));
    // before any round, the listing already shows the failure
    for (name, _) in &bad {
        match rt.get(&s, name).unwrap().state {
            ViewState::Failed { error } => {
                assert!(error.starts_with("unsupported-option"), "{name}: {error}")
            }
            other => panic!("{name}: {other:?} before the first round"),
        }
    }
    rt.round(&s);
    upd(&s, "INSERT DATA { :d org:memberOf :t2 }");
    rt.round(&s);
    assert_eq!(rt.stats(&s).circuits, 1, "only the good view runs");
    assert_eq!(
        read(&rt, &s, "good", None).unwrap(),
        oracle(&s, TEAM_SIZES, None)
    );
    for (name, _) in &bad {
        match rt.get(&s, name).unwrap().state {
            ViewState::Failed { error } => {
                assert!(error.starts_with("unsupported-option"), "{name}: {error}")
            }
            other => panic!("{name}: {other:?}"),
        }
        let e = read(&rt, &s, name, None).unwrap_err();
        assert!(e.to_string().contains("unsupported-option"), "{name}: {e}");
        assert!(
            !root.join("views").join(name).join("main").exists(),
            "{name} has no state"
        );
        // a rebuild checks the definition again and does not run it
        rt.rebuild(name).unwrap();
    }
    rt.round(&s);
    assert_eq!(rt.stats(&s).circuits, 1, "a rebuild does not run them");
    for (name, _) in &bad {
        assert!(
            matches!(rt.get(&s, name).unwrap().state, ViewState::Failed { .. }),
            "{name} after a rebuild"
        );
    }
    // a corrected definition replaces the file and runs
    rt.put(&s, "at-commit", base()).unwrap();
    rt.round(&s);
    assert_eq!(
        read(&rt, &s, "at-commit", None).unwrap(),
        oracle(&s, TEAM_SIZES, None)
    );
    rt.close(&s);
}

/// The members that only format 3 holds (spec F13 §8.4), `onFailure` and `declassify`,
/// in a format 1 `view.json` mark that view failed with `unsupported-option` unless
/// they hold their defaults. They do not make the whole set unreadable, so the other
/// views of the dataset still run and can still be changed.
#[test]
fn later_members_in_format_1_fail_only_their_view() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let s = persistent(dir.path(), true);
    load(&s);
    let query = serde_json::Value::from(q(TEAM_SIZES));
    let bad = [
        ("on-failure", "onFailure", serde_json::json!("reject")),
        ("declassify", "declassify", serde_json::json!(true)),
    ];
    // the defaults mean what Phase 1 does and run
    let defaults = [
        ("suspend", "onFailure", serde_json::json!("suspend")),
        ("not-declassified", "declassify", serde_json::json!(false)),
    ];
    for (name, member, value) in bad.iter().chain(&defaults) {
        let mut v = serde_json::json!({"format": 1, "query": query});
        v[*member] = value.clone();
        let d = root.join("views").join(name);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("view.json"), serde_json::to_vec(&v).unwrap()).unwrap();
    }
    super::views::write(&root, "good", &ViewDef::table(q(TEAM_SIZES))).unwrap();
    let rt = runtime(&s, Some(root.clone()));
    rt.round(&s);
    for name in ["good", "suspend", "not-declassified"] {
        assert_eq!(
            read(&rt, &s, name, None).unwrap(),
            oracle(&s, TEAM_SIZES, None),
            "{name}"
        );
    }
    assert_eq!(
        rt.stats(&s).circuits,
        1,
        "the views that run share a circuit"
    );
    for (name, ..) in &bad {
        match rt.get(&s, name).unwrap().state {
            ViewState::Failed { error } => {
                assert!(error.starts_with("unsupported-option"), "{name}: {error}")
            }
            other => panic!("{name}: {other:?}"),
        }
    }
    // a definition that names the defaults is written without them, so a release that
    // reads only the Phase 1 members still reads the file
    let def: ViewDef = serde_json::from_value(
        serde_json::json!({"query": query, "onFailure": "suspend", "declassify": false}),
    )
    .unwrap();
    rt.put(&s, "explicit-defaults", def).unwrap();
    let written: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.join("views/explicit-defaults/view.json")).unwrap(),
    )
    .unwrap();
    const PHASE_1: &[&str] = &[
        "format",
        "query",
        "storedQuery",
        "mode",
        "graph",
        "principal",
        "provenance",
        "maintenance",
        "branches",
        "memoryBytes",
        "keepCommits",
    ];
    for k in written.as_object().unwrap().keys() {
        assert!(PHASE_1.contains(&k.as_str()), "{k} is written: {written}");
    }
    // a definition with the member is refused, and one without it replaces the file
    let def: ViewDef =
        serde_json::from_value(serde_json::json!({"query": query, "declassify": true})).unwrap();
    let e = rt.put(&s, "declassify", def).unwrap_err();
    assert_eq!(e.code(), "unsupported-option", "{e}");
    rt.put(&s, "declassify", ViewDef::table(q(TEAM_SIZES)))
        .unwrap();
    rt.round(&s);
    assert_eq!(
        read(&rt, &s, "declassify", None).unwrap(),
        oracle(&s, TEAM_SIZES, None)
    );
    rt.close(&s);
}

/// The views of the crash tests: a group, an optional, a negation and a distinct.
const CRASH_VIEWS: &[(&str, &str)] = &[
    ("team-sizes", TEAM_SIZES),
    (
        "ages",
        "SELECT ?p ?t ?a WHERE { ?p org:memberOf ?t OPTIONAL { ?p :age ?a } }",
    ),
    (
        "stayed",
        "SELECT ?p WHERE { ?p org:memberOf ?t MINUS { ?p :left true } }",
    ),
    ("teams", "SELECT DISTINCT ?t WHERE { ?p org:memberOf ?t }"),
];

/// The env var that names the crash a child process runs, and its directory.
const CRASH_CHILD: &str = "SPARKLES_VIEW_CRASH_CHILD";
const CRASH_DIR: &str = "SPARKLES_VIEW_CRASH_DIR";
/// The exit code of a child that stopped where its crash was injected.
const CRASHED: i32 = 86;

/// Stop the process now, as a crash would: no destructor runs, so nothing is
/// closed, flushed or checkpointed.
fn crash(_: &Store) {
    std::process::exit(CRASHED);
}

/// Define the crash views, build them and checkpoint them, then commit a few changes
/// that their next pass has to apply.
fn crash_setup(s: &Store, rt: &Runtime) {
    load(s);
    for (name, query) in CRASH_VIEWS {
        rt.put(s, name, ViewDef::table(q(query))).unwrap();
    }
    rt.round(s);
    rt.checkpoint(s);
    upd(s, "INSERT DATA { :d org:memberOf :t2 . :d :age 20 }");
    upd(s, "INSERT DATA { :b :left true }");
    upd(s, "DELETE DATA { :a org:memberOf :t1 }");
}

/// The crash `name` of a child process: each runs up to its crash and stops there.
fn crash_child(name: &str, dir: &std::path::Path) {
    let s = persistent(dir, true);
    let rt = runtime(&s, Some(dir.to_path_buf()));
    crash_setup(&s, &rt);
    match name {
        // the commits are durable and no pass ran
        "after-commit" => crash(&s),
        // the pass applied the commits in memory and nothing was checkpointed
        "pass-applied" => {
            s.set_failpoint("view-pass-applied", Some(Arc::new(crash)));
            rt.round(&s);
        }
        // a checkpoint's file is written and not yet renamed into place
        "checkpoint-written" => {
            rt.round(&s);
            s.set_failpoint("view-checkpoint-written", Some(Arc::new(crash)));
            rt.checkpoint(&s);
        }
        // a compaction built the new generation and has not switched to it
        "compact-built" | "compact-before-current" => {
            rt.round(&s);
            rt.checkpoint(&s);
            upd(&s, "INSERT DATA { :e org:memberOf :t3 }");
            let fp: &'static str = if name == "compact-built" {
                "compact-built"
            } else {
                "compact-before-current"
            };
            s.set_failpoint(fp, Some(Arc::new(crash)));
            s.compact().unwrap();
        }
        // the switch finished and the views' first pass after it is applied in
        // memory, with their state moved to the new generation's ids
        "pass-after-switch" => {
            s.compact().unwrap();
            upd(&s, "INSERT DATA { :e org:memberOf :t3 }");
            s.set_failpoint("view-pass-applied", Some(Arc::new(crash)));
            rt.round(&s);
        }
        other => panic!("no crash {other}"),
    }
    panic!("the crash {name} was not reached");
}

/// Run crash `name` in a child process, then open the dataset and check that every
/// view gives the oracle's answer, at once and after a further commit.
fn crash_and_recover(test: &str, name: &str) {
    let dir = tempfile::tempdir().unwrap();
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", test, "--nocapture"])
        .env(CRASH_CHILD, name)
        .env(CRASH_DIR, dir.path())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while child.try_wait().unwrap().is_none() {
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("crash child {name} did not finish");
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(
        output.status.code(),
        Some(CRASHED),
        "crash child {name} did not stop at its crash: {}\n{}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let s = persistent(dir.path(), true);
    let rt = runtime(&s, Some(dir.path().to_path_buf()));
    rt.round(&s);
    // every view loads its newest complete checkpoint and applies the commits since
    let st = rt.stats(&s);
    assert_eq!(
        st.loaded,
        CRASH_VIEWS.len() as u64,
        "{name}: checkpoints loaded"
    );
    assert_eq!(st.resets, 0, "{name}: no view was evaluated again");
    let check = |what: &str| {
        for (view, query) in CRASH_VIEWS {
            assert_eq!(
                read(&rt, &s, view, None).unwrap(),
                oracle(&s, query, None),
                "{name}: view {view} {what}"
            );
        }
    };
    check("after the open");
    upd(&s, "INSERT DATA { :f org:memberOf :t1 . :c :left true }");
    rt.round(&s);
    check("after a further commit");
    // the next checkpoint leaves no file of the interrupted one behind
    rt.checkpoint(&s);
    for (view, _) in CRASH_VIEWS {
        let state = dir.path().join("views").join(view).join("main");
        let names: Vec<String> = std::fs::read_dir(&state)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert!(
            names.iter().all(|n| n.ends_with(".bin")),
            "{name}: view {view} keeps {names:?}"
        );
        assert_eq!(names.len(), 1, "{name}: view {view} keeps {names:?}");
    }
    rt.close(&s);
}

/// Spec F13 §11 recovery tests: a crash between a commit and its pass, during a
/// checkpoint and during a generation switch, followed by an open, gives the oracle's
/// answer. Each crash runs in a child process that stops with no cleanup.
#[test]
fn views_recover_from_crashes() {
    const TEST: &str = "runtime_tests::views_recover_from_crashes";
    if let Ok(name) = std::env::var(CRASH_CHILD) {
        let dir = std::env::var(CRASH_DIR).expect("the crash directory");
        crash_child(&name, std::path::Path::new(&dir));
        return;
    }
    for name in [
        "after-commit",
        "pass-applied",
        "checkpoint-written",
        "compact-built",
        "compact-before-current",
        "pass-after-switch",
    ] {
        crash_and_recover(TEST, name);
    }
}

/// Item 419: a live query with ORDER BY and LIMIT streams its rows with positions, a
/// client that applies them keeps the window in order, its diffs do not merge, and a
/// resume starts with a reset.
#[test]
fn an_ordered_live_query_streams_positions() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let query = "SELECT ?p ?a WHERE { ?p :age ?a } ORDER BY DESC(?a) LIMIT 2";
    let live = rt
        .live(&s, &q(query), None, &LiveOptions::default())
        .unwrap();
    let one = |r: &super::live::LiveRow| r.terms.iter().map(show).collect::<Vec<_>>().join(" ");
    let mut client: Vec<String> = Vec::new();
    let apply = |client: &mut Vec<String>, e: &LiveEvent| match e {
        LiveEvent::Snapshot { rows, .. } => {
            *client = rows.iter().map(one).collect();
            let at: Vec<Option<u64>> = rows.iter().map(|r| r.position).collect();
            assert_eq!(at, (0..rows.len() as u64).map(Some).collect::<Vec<_>>());
        }
        LiveEvent::Diff { removed, added, .. } => {
            let mut gone: Vec<u64> = removed
                .iter()
                .map(|r| r.position.expect("a position"))
                .collect();
            gone.sort_unstable_by(|a, b| b.cmp(a));
            for p in gone {
                client.remove(p as usize);
            }
            let mut came: Vec<(u64, String)> = added
                .iter()
                .map(|r| (r.position.expect("a position"), one(r)))
                .collect();
            came.sort();
            for (p, r) in came {
                client.insert(p as usize, r);
            }
        }
        other => panic!("{other:?}"),
    };
    let first = live.try_next().unwrap();
    apply(&mut client, &first);
    assert_eq!(client, ["c 50", "b 40"]);
    upd(&s, "INSERT DATA { :d :age 45 }");
    rt.round(&s);
    let e = live.try_next().expect("a row entered");
    assert!(e.merge(&e).is_none(), "positioned diffs do not merge");
    apply(&mut client, &e);
    assert_eq!(client, ["c 50", "d 45"]);
    // a row that moves inside the window and keeps its terms
    upd(
        &s,
        "DELETE DATA { :d :age 45 } ; INSERT DATA { :d :age 55 }",
    );
    rt.round(&s);
    apply(&mut client, &live.try_next().expect("a row moved"));
    assert_eq!(client, ["d 55", "c 50"]);
    upd(&s, "DELETE DATA { :c :age 50 }");
    rt.round(&s);
    apply(&mut client, &live.try_next().expect("a row left"));
    assert_eq!(client, ["d 55", "b 40"]);
    // a commit after the window sends nothing
    upd(&s, "INSERT DATA { :e :age 1 }");
    rt.round(&s);
    assert!(live.try_next().is_none());
    // a resume at the circuit's commit starts with a reset as well, since a circuit
    // built again may order ties otherwise
    let at = rt
        .live(
            &s,
            &q(query),
            None,
            &LiveOptions {
                after: Some(s.snapshot().commit),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(matches!(
        at.try_next(),
        Some(LiveEvent::Snapshot { reset: true, .. })
    ));
    let before = s.snapshot().commit;
    upd(&s, "INSERT DATA { :f :age 60 }");
    rt.round(&s);
    let resumed = rt
        .live(
            &s,
            &q(query),
            None,
            &LiveOptions {
                after: Some(before),
                ..Default::default()
            },
        )
        .unwrap();
    match resumed.try_next().unwrap() {
        LiveEvent::Snapshot { reset, rows, .. } => {
            assert!(reset);
            assert_eq!(rows.iter().map(one).collect::<Vec<_>>(), ["f 60", "d 55"]);
        }
        other => panic!("{other:?}"),
    }
}

/// The events a live query holds now.
fn drain(l: &super::live::LiveQuery) -> Vec<LiveEvent> {
    std::iter::from_fn(|| l.try_next()).collect()
}

/// A live query whose ordered window fails a pass publishes nothing of that pass: the
/// subscriber receives only the error, and a new evaluation gives the query's rows.
fn a_failed_window_pass_publishes_nothing(
    setup: &str,
    change: &str,
    budget: Option<u64>,
    arm: impl FnOnce(),
    code: &str,
) {
    let s = Store::in_memory(StoreOptions::default());
    upd(&s, setup);
    let rt = runtime(&s, None);
    let query = "SELECT ?s ?v WHERE { ?s :v ?v } ORDER BY ?v LIMIT 2";
    let l = rt
        .live(
            &s,
            &q(query),
            None,
            &LiveOptions {
                max_memory_bytes: budget,
                ..Default::default()
            },
        )
        .unwrap();
    let first = l.try_next().expect("the first rows");
    let (_, rows) = live_rows(&first);
    assert_eq!(rows.len(), 2);
    upd(&s, change);
    struct ClearHooks;
    impl Drop for ClearHooks {
        fn drop(&mut self) {
            super::runtime::PASS_CANCEL.with(|c| *c.borrow_mut() = None);
            super::ops::window::CANCEL_PLACING.with(|c| *c.borrow_mut() = None);
        }
    }
    let clear = ClearHooks;
    arm();
    rt.round(&s);
    drop(clear);
    let events = drain(&l);
    assert!(
        matches!(&events[..], [LiveEvent::Error { code: c, .. }] if c == code),
        "{events:?}"
    );
    let again = rt
        .live(&s, &q(query), None, &LiveOptions::default())
        .unwrap();
    let e = again.try_next().expect("the rows again");
    assert_eq!(e.commit(), Some(s.snapshot().commit));
    let mut want = oracle(&s, query, None);
    let mut got = live_rows(&e).1;
    want.sort();
    got.sort();
    assert_eq!(got, want);
}

/// A commit whose changes' keys pass a live window's budget ends the query with
/// `over-budget`, although the window that would follow fits it.
#[test]
fn a_window_over_budget_publishes_nothing() {
    let setup = format!(
        "INSERT DATA {{ {} }}",
        (0..10)
            .map(|i| format!(":s{i} :v {i}"))
            .collect::<Vec<_>>()
            .join(" . ")
    );
    let change = format!(
        "INSERT DATA {{ {} }}",
        (0..3000)
            .map(|i| format!(":n{i} :v {}", -1 - i))
            .collect::<Vec<_>>()
            .join(" . ")
    );
    a_failed_window_pass_publishes_nothing(&setup, &change, Some(64 << 10), || {}, "over-budget");
}

/// A pass cancelled while a live window refills its reserve ends the query with
/// `pass-timeout`, though too few rows follow for a periodic check.
#[test]
fn a_window_cancelled_while_refilling_publishes_nothing() {
    let setup = format!(
        "INSERT DATA {{ {} }}",
        (0..200)
            .map(|i| format!(":s{i} :v {i}"))
            .collect::<Vec<_>>()
            .join(" . ")
    );
    // the first 101 rows leave, so the reserve of 100 runs out and the window refills
    let change = format!(
        "DELETE DATA {{ {} }}",
        (0..101)
            .map(|i| format!(":s{i} :v {i}"))
            .collect::<Vec<_>>()
            .join(" . ")
    );
    let arm = || {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        super::runtime::PASS_CANCEL.with(|c| *c.borrow_mut() = Some(flag.clone()));
        super::ops::window::CANCEL_PLACING.with(|c| *c.borrow_mut() = Some((3, flag)));
    };
    a_failed_window_pass_publishes_nothing(&setup, &change, None, arm, "pass-timeout");
}

/// A checkpoint written by the previous compiler before shared-variable EXISTS slices
/// switched from `Op::Match` to substitution is skipped at the fingerprint check before
/// decoding, and the rebuilt view matches the direct query.
#[test]
fn shared_exists_window_skips_old_compiler_checkpoint() {
    const QUERY: &str = "SELECT ?outer WHERE {
        VALUES ?outer { 1 2 }
        FILTER EXISTS {
            { SELECT REDUCED ?outer ?x WHERE { VALUES (?outer ?x) { (1 10) (2 20) } } ORDER BY ?x LIMIT 1 }
        }
    }";

    let dir = tempfile::tempdir().unwrap();
    {
        let s = persistent(dir.path(), true);
        load(&s);
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.put(&s, "shared_exists", ViewDef::table(QUERY)).unwrap();
        rt.round(&s);
        assert_eq!(
            read(&rt, &s, "shared_exists", None).unwrap(),
            oracle(&s, QUERY, None)
        );
        rt.close(&s);
    }

    // Rewrite the checkpoint's header to the old compiler's fingerprint while keeping
    // the valid decodable body and CRC32: if recovery did not skip on fingerprint before
    // `Circuit::decode`, the body would decode and increment `loaded`.
    let files = super::persist::list(&dir.path().join("views/shared_exists/main"));
    assert_eq!(files.len(), 1, "expected one checkpoint");
    let raw = std::fs::read(&files[0].1).unwrap();
    let (header, body) = super::persist::decode_as(super::persist::VIEW, &raw).unwrap();
    let parsed = spargebra::SparqlParser::new().parse_query(QUERY).unwrap();
    let old_fp =
        super::runtime::checkpoint_fingerprint_for_compiler("f13-phase2-3", &parsed, QUERY);
    let new_fp = super::runtime::checkpoint_fingerprint_for_compiler(
        super::runtime::COMPILER,
        &parsed,
        QUERY,
    );
    assert_eq!(header.fingerprint, new_fp);
    assert_ne!(old_fp, new_fp);
    let old_bytes = super::persist::encode_as(
        super::persist::VIEW,
        &super::persist::Header {
            fingerprint: old_fp,
            ..header
        },
        body,
    );
    std::fs::write(&files[0].1, &old_bytes).unwrap();

    {
        let s = persistent(dir.path(), true);
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.round(&s);
        assert_eq!(
            rt.stats(&s).loaded,
            0,
            "old-compiler checkpoint must be skipped before decoding"
        );
        let got = read(&rt, &s, "shared_exists", None).unwrap();
        let want = oracle(&s, QUERY, None);
        assert_eq!(got, want);
        assert_eq!(got, vec!["1".to_string(), "2".to_string()]);
        rt.close(&s);
    }

    // The replacement checkpoint written under the new compiler loads on the next restart.
    {
        let s = persistent(dir.path(), true);
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.round(&s);
        assert_eq!(rt.stats(&s).loaded, 1, "new-compiler checkpoint loads");
        assert_eq!(
            read(&rt, &s, "shared_exists", None).unwrap(),
            oracle(&s, QUERY, None)
        );
        rt.close(&s);
    }
}

/// A materialized-inference view of a GeoSPARQL metric property that the previous
/// compiler checkpointed with a stale length is refused on recovery and built again. The
/// previous compiler did not read the geometries' `geo:asWKT` literals for the metric
/// property, so a WKT-only edit left its state stale, and the checkpoint it wrote after
/// that edit records the latest commit. Without the compiler bump the stale state loads
/// with nothing to apply and stays published until another write arrives.
#[test]
fn computed_geo_view_skips_old_compiler_checkpoint() {
    const INFERRED: &str = "urn:x-sparkles:inferred";
    const QUERY: &str = "SELECT ?len WHERE { \
        <http://ex/g> <http://www.opengis.net/ont/geosparql#hasMetricLength> ?len }";
    struct Materialized;
    impl Host for Materialized {
        fn access(&self, _: Option<&str>) -> sparkles_core::Result<Option<Arc<GraphAccess>>> {
            Ok(None)
        }
        fn stored_query(&self, _: &str) -> sparkles_core::Result<String> {
            Err(sparkles_core::error::Error::NotFound("none".into()))
        }
        fn inference(&self) -> Option<super::Inference> {
            super::Inference::new(None, vec![INFERRED.into()])
        }
    }
    let open = |dir: &std::path::Path| {
        let s = persistent(dir, true);
        s.enable_geo(sparkles_core::geo::GeoConfig {
            query_rewrite: true,
            ..sparkles_core::geo::GeoConfig::default()
        })
        .expect("enable geo");
        s.wait_geo();
        s
    };
    let start = |s: &Store, dir: &std::path::Path| {
        let rt = Runtime::open(
            Some(dir.to_path_buf()),
            s.dataset_id(),
            RuntimeOptions::default(),
        );
        rt.set_host(Arc::new(Materialized));
        rt
    };
    let dir = tempfile::tempdir().unwrap();
    let views = dir.path().join("views/geo_len/main");
    let before = {
        let s = open(dir.path());
        upd(
            &s,
            "PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
             INSERT DATA { :g geo:asWKT \"LINESTRING(0 0, 0 1)\"^^geo:wktLiteral }",
        );
        s.wait_geo();
        let rt = start(&s, dir.path());
        rt.put(&s, "geo_len", ViewDef::table(QUERY)).unwrap();
        rt.round(&s);
        let got = read(&rt, &s, "geo_len", None).unwrap();
        assert_eq!(got, oracle(&s, QUERY, None));
        assert_eq!(got.len(), 1, "the dataset computes the metric length");
        rt.close(&s);
        got
    };
    let files = super::persist::list(&views);
    assert_eq!(files.len(), 1, "expected one checkpoint");
    let raw = std::fs::read(&files[0].1).unwrap();
    let (header, body) = super::persist::decode_as(super::persist::VIEW, &raw).unwrap();
    let body = body.to_vec();

    // a WKT-only edit the previous compiler did not apply to the view
    let latest = {
        let s = open(dir.path());
        upd(
            &s,
            "PREFIX geo: <http://www.opengis.net/ont/geosparql#> \
             DELETE { :g geo:asWKT ?w } \
             INSERT { :g geo:asWKT \"LINESTRING(0 0, 0 2)\"^^geo:wktLiteral } \
             WHERE { :g geo:asWKT ?w }",
        );
        s.wait_geo();
        let want = oracle(&s, QUERY, None);
        assert_ne!(want, before, "the geometry edit changes the length");
        s.snapshot().commit
    };
    assert!(latest > header.commit);

    let parsed = spargebra::SparqlParser::new().parse_query(QUERY).unwrap();
    let inf = super::Inference::new(None, vec![INFERRED.into()]).unwrap();
    let fp = |compiler: &str| {
        super::runtime::checkpoint_fingerprint_for_compiler_with(
            compiler,
            &parsed,
            QUERY,
            Some(&inf),
        )
    };
    assert_eq!(header.fingerprint, fp(super::runtime::COMPILER));
    assert_ne!(fp("f13-phase2-7"), fp(super::runtime::COMPILER));
    // the stale state at the latest commit, as the previous compiler checkpointed it
    let plant = |fingerprint: u64| {
        for (_, path) in super::persist::list(&views) {
            std::fs::remove_file(path).unwrap();
        }
        let bytes = super::persist::encode_as(
            super::persist::VIEW,
            &super::persist::Header {
                commit: latest,
                fingerprint,
                ..header
            },
            &body,
        );
        std::fs::write(views.join(super::persist::file_name(latest)), bytes).unwrap();
    };

    // the hazard: a stale state that the current compiler accepts loads and is published
    plant(fp(super::runtime::COMPILER));
    {
        let s = open(dir.path());
        let rt = start(&s, dir.path());
        rt.round(&s);
        assert_eq!(rt.stats(&s).loaded, 1);
        assert_eq!(read(&rt, &s, "geo_len", None).unwrap(), before);
        rt.close(&s);
    }

    // the previous compiler's checkpoint is skipped and the view is built again, with no
    // write after the upgrade
    plant(fp("f13-phase2-7"));
    {
        let s = open(dir.path());
        let rt = start(&s, dir.path());
        rt.round(&s);
        assert_eq!(
            rt.stats(&s).loaded,
            0,
            "the previous compiler's checkpoint must be skipped"
        );
        assert_eq!(s.snapshot().commit, latest, "no write after the upgrade");
        let got = read(&rt, &s, "geo_len", None).unwrap();
        assert_eq!(got, oracle(&s, QUERY, None));
        assert_ne!(got, before, "the rebuilt view follows the geometry edit");
        rt.close(&s);
    }
}

/// Maintained SUM/AVG views with arbitrary-precision values checkpoint and recover across
/// restarts and enforce caps only after cancellation and averaging.
#[test]
fn big_numeric_sum_avg_view_checkpoints_and_recovers() {
    let dir = tempfile::tempdir().unwrap();
    let s = persistent(dir.path(), true);
    let max_int = "9".repeat(4_096);
    let setup = format!(
        "INSERT DATA {{ \
         :a :g :g1 ; :v \"{max_int}\"^^<http://www.w3.org/2001/XMLSchema#integer> . \
         :b :g :g1 ; :v \"{max_int}\"^^<http://www.w3.org/2001/XMLSchema#integer> . \
         :c :g :g1 ; :v \"-{max_int}\"^^<http://www.w3.org/2001/XMLSchema#integer> . \
         :d :g :g2 ; :v \"{max_int}\"^^<http://www.w3.org/2001/XMLSchema#integer> . \
         :e :g :g2 ; :v \"{max_int}\"^^<http://www.w3.org/2001/XMLSchema#integer> . \
         :f :g :decimal ; :v 0.00000000000000000004 . \
         :g :g :decimal ; :v 0.00000000000000000002 \
         }}"
    );
    upd(&s, &setup);
    let sum_q = "SELECT ?g (SUM(?v) AS ?s) WHERE { ?x :g ?g ; :v ?v } GROUP BY ?g";
    let avg_q = "SELECT ?g (AVG(?v) AS ?a) WHERE { ?x :g ?g ; :v ?v } GROUP BY ?g";
    {
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.put(&s, "big-sum", ViewDef::table(q(sum_q))).unwrap();
        rt.put(&s, "big-avg", ViewDef::table(q(avg_q))).unwrap();
        rt.round(&s);
        let mut got_sum = read(&rt, &s, "big-sum", None).unwrap();
        let mut want_sum = oracle(&s, sum_q, None);
        got_sum.sort();
        want_sum.sort();
        assert_eq!(got_sum, want_sum);
        let mut got_avg = read(&rt, &s, "big-avg", None).unwrap();
        let mut want_avg = oracle(&s, avg_q, None);
        got_avg.sort();
        want_avg.sort();
        assert_eq!(got_avg, want_avg);
        rt.close(&s);
    }
    // Checkpoints were written for both views holding big-number state.
    let sum_state_dir = dir.path().join("views/big-sum/main");
    let sum_files = super::persist::list(&sum_state_dir);
    assert_eq!(sum_files.len(), 1, "big-number SUM view must checkpoint");
    assert_eq!(
        super::persist::list(&dir.path().join("views/big-avg/main")).len(),
        1,
        "big-number AVG view must checkpoint"
    );

    drop(s);
    let s = persistent(dir.path(), true);
    let rt = runtime(&s, Some(dir.path().to_path_buf()));
    rt.round(&s);
    assert_eq!(rt.stats(&s).loaded, 2);
    assert_eq!(rt.stats(&s).resets, 0);

    let check_decimal = |sum: &str, avg: &str| {
        let decimal_row = |name| {
            read(&rt, &s, name, None)
                .unwrap()
                .into_iter()
                .find(|row| row.starts_with("decimal "))
                .unwrap()
        };
        assert_eq!(decimal_row("big-sum"), format!("decimal {sum}"));
        assert_eq!(decimal_row("big-avg"), format!("decimal {avg}"));
    };
    check_decimal("0.00000000000000000006", "0.00000000000000000003");

    // Retract the values only after recovery so both restored maps must take them back.
    upd(
        &s,
        &format!(
            "DELETE DATA {{
                :e :g :g2 ; :v \"{max_int}\"^^<http://www.w3.org/2001/XMLSchema#integer> .
                :f :g :decimal ; :v 0.00000000000000000004
            }}"
        ),
    );
    rt.round(&s);
    assert_eq!(
        rt.stats(&s).resets,
        0,
        "retractions use the recovered state"
    );
    check_decimal("0.00000000000000000002", "0.00000000000000000002");
    assert_eq!(
        read(&rt, &s, "big-sum", None).unwrap(),
        oracle(&s, sum_q, None)
    );
    assert_eq!(
        read(&rt, &s, "big-avg", None).unwrap(),
        oracle(&s, avg_q, None)
    );
    rt.close(&s);
}

#[test]
fn sum_view_rebuilds_a_phase2_4_checkpoint() {
    use super::persist::{self, Writer};
    use super::terms::Terms;
    use super::zset::ZSet;
    use sha2::{Digest, Sha256};
    use sparkles_core::id::Id;

    let dir = tempfile::tempdir().unwrap();
    let s = persistent(dir.path(), true);
    let big = "\"99999999999999999999999\"^^<http://www.w3.org/2001/XMLSchema#integer>";
    upd(&s, &format!("INSERT DATA {{ :g :v 4, {big} }}"));
    let query = q("SELECT ?g (SUM(?v) AS ?s) WHERE { ?g :v ?v } GROUP BY ?g");
    let state_dir = dir.path().join("views/legacy-sum/main");
    {
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.put(&s, "legacy-sum", ViewDef::table(query.clone()))
            .unwrap();
        rt.round(&s);
        rt.close(&s);
    }

    let snap = s.snapshot();
    let terms = Terms::default();
    let group = snap.lookup_iri("http://ex/g").unwrap();
    let mut saved = ZSet::new();
    saved.add(vec![group, Id::UNDEF].into(), 1);
    let mut legacy = Writer::new(&snap, &terms);
    legacy.zset(&saved).unwrap();
    // Compiler f13-phase2-4 wrote the group and its last output before the SUM state.
    // Project, extend and the single triple-pattern child held no checkpoint state.
    legacy.u64(1);
    legacy.row(&[group]).unwrap();
    legacy.i64(2);
    legacy.u64(1);
    legacy.row(&[group, Id::UNDEF]).unwrap();
    legacy.i64(2); // rows
    legacy.i64(1); // the old compiler classified the big integer as an error
    legacy.i64(0); // unbound arguments
    legacy.i128(4); // integer subtotal
    legacy.u64(0); // decimal map
    legacy.u64(0); // float map
    legacy.u64(0); // double map

    let parsed = spargebra::SparqlParser::new().parse_query(&query).unwrap();
    let mut key = Sha256::new();
    key.update(b"f13-phase2-4\0");
    key.update(super::runtime::key::normalized(&parsed, &query));
    key.update([0]);
    key.update(0u64.to_le_bytes()); // unrestricted access
    let mut fingerprint = Sha256::new();
    fingerprint.update(&key.finalize()[..8]);
    fingerprint.update(b"\0aggregate-errors\0");
    fingerprint.update(sparql::AggregateErrors::default().as_str());
    let fingerprint = u64::from_le_bytes(fingerprint.finalize()[..8].try_into().unwrap());

    let files = persist::list(&state_dir);
    assert_eq!(files.len(), 1);
    let latest = &files[0].1;
    let bytes = std::fs::read(latest).unwrap();
    let (mut header, _) = persist::decode(&bytes).unwrap();
    assert_ne!(
        fingerprint, header.fingerprint,
        "f13-phase2-4 must have a distinct key"
    );
    header.fingerprint = fingerprint;
    std::fs::write(latest, persist::encode(&header, &legacy.finish())).unwrap();
    drop(snap);
    drop(s);

    let s = persistent(dir.path(), true);
    let rt = runtime(&s, Some(dir.path().to_path_buf()));
    rt.round(&s);
    let stats = rt.stats(&s);
    assert_eq!(stats.loaded, 0);
    assert_eq!(stats.passes, 1, "the view was built from the store");
    assert_eq!(
        read(&rt, &s, "legacy-sum", None).unwrap(),
        ["g 100000000000000000000003"]
    );
    upd(&s, &format!("DELETE DATA {{ :g :v {big} }}"));
    rt.round(&s);
    assert_eq!(read(&rt, &s, "legacy-sum", None).unwrap(), ["g 4"]);
    rt.close(&s);
}

#[test]
fn maintained_numeric_aggregates_use_arq_avg_and_staged_float_promotion() {
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "PREFIX xsd: <http://www.w3.org/2001/XMLSchema#>
         INSERT DATA {
            :a :g :decimal ; :v 100000000000000000000.0 .
            :b :g :decimal ; :v 100000000000000000000.0 .
            :c :g :decimal ; :v -100000000000000000000.0 .
            :d :g :decimal ; :v -100000000000000000000.0 .
            :e :g :decimal ; :v 0.0 .
            :f :g :decimal ; :v 0.000000000000000001 .
            :g :g :float ; :v \"2e38\"^^xsd:float .
            :h :g :float ; :v \"3e38\"^^xsd:float .
            :i :g :float ; :v \"0\"^^xsd:double .
            :j :g :fixed ; :v 1.000000059604644776 .
            :k :g :fixed ; :v \"0\"^^xsd:float .
            :l :g :fixed ; :v \"0\"^^xsd:double .
            :m :g :cancelled ; :v 1.000000059604644776 .
            :n :g :cancelled ; :v 0.00000000000000000001 .
            :o :g :cancelled ; :v -0.00000000000000000001 .
            :p :g :cancelled ; :v \"0\"^^xsd:float .
            :r :g :cancelled ; :v \"0\"^^xsd:double .
         }",
    );
    let rt = runtime(&s, None);
    rt.put(
        &s,
        "numeric",
        ViewDef::table(q("SELECT ?g (SUM(?v) AS ?s) (AVG(?v) AS ?a)
                          WHERE { ?x :g ?g ; :v ?v } GROUP BY ?g")),
    )
    .unwrap();
    rt.round(&s);
    assert_eq!(
        read(&rt, &s, "numeric", None).unwrap(),
        [
            "cancelled 1 0.2",
            "decimal 0.000000000000000001 0.000000000000000000166667",
            "fixed 1 0.3333333333333333",
            "float INF INF",
        ]
    );
}

#[test]
fn maintained_integer_avg_fits_tight_view_budget() {
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        "INSERT DATA { :a :v 4611686018427387904 . :b :v 4611686018427387904 }",
    );
    let rt = runtime(&s, None);
    let mut def = ViewDef::table(q("SELECT (AVG(?v) AS ?a) WHERE { ?x :v ?v }"));
    def.memory_bytes = 16 * 1024;
    rt.put(&s, "integer-avg", def).unwrap();
    rt.round(&s);
    assert_eq!(
        read(&rt, &s, "integer-avg", None).unwrap(),
        ["4611686018427387904"]
    );

    upd(&s, "INSERT DATA { :c :v 0 }");
    rt.round(&s);
    assert_eq!(
        read(&rt, &s, "integer-avg", None).unwrap(),
        ["3074457345618258602.666666666666666666666667"]
    );
}

#[test]
fn maintained_decimal_avg_updates_retracts_and_rebuilds_old_checkpoint() {
    let dir = tempfile::tempdir().unwrap();
    let query = q("SELECT (AVG(?v) AS ?a) WHERE { ?x :v ?v }");
    {
        let s = persistent(dir.path(), true);
        upd(&s, "INSERT DATA { :a :v -2.0 . :b :v 0 . :c :v 0 }");
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.put(&s, "decimal-avg", ViewDef::table(&query)).unwrap();
        rt.round(&s);
        assert_eq!(
            read(&rt, &s, "decimal-avg", None).unwrap(),
            ["-0.666666666666666666666667"]
        );
        upd(&s, "DELETE DATA { :c :v 0 }");
        rt.round(&s);
        assert_eq!(read(&rt, &s, "decimal-avg", None).unwrap(), ["-1"]);
        upd(&s, "INSERT DATA { :c :v 0 }");
        rt.round(&s);
        rt.close(&s);
    }

    {
        let s = persistent(dir.path(), true);
        let rt = runtime(&s, Some(dir.path().to_path_buf()));
        rt.round(&s);
        assert_eq!(rt.stats(&s).loaded, 1);
        assert_eq!(
            read(&rt, &s, "decimal-avg", None).unwrap(),
            ["-0.666666666666666666666667"]
        );
        rt.close(&s);
    }

    let files = super::persist::list(&dir.path().join("views/decimal-avg/main"));
    let latest = &files.first().unwrap().1;
    let raw = std::fs::read(latest).unwrap();
    let (mut header, body) = super::persist::decode_as(super::persist::VIEW, &raw).unwrap();
    let parsed = spargebra::SparqlParser::new().parse_query(&query).unwrap();
    let old_fingerprint =
        super::runtime::checkpoint_fingerprint_for_compiler("f13-phase2-6", &parsed, &query);
    assert_ne!(header.fingerprint, old_fingerprint);
    header.fingerprint = old_fingerprint;
    let old_bytes = super::persist::encode_as(super::persist::VIEW, &header, body);
    std::fs::write(latest, old_bytes).unwrap();

    let s = persistent(dir.path(), true);
    let rt = runtime(&s, Some(dir.path().to_path_buf()));
    rt.round(&s);
    assert_eq!(rt.stats(&s).loaded, 0);
    assert_eq!(
        read(&rt, &s, "decimal-avg", None).unwrap(),
        ["-0.666666666666666666666667"]
    );
    rt.close(&s);
}

#[test]
fn view_checkpoint_tracks_union_default_graph_in_both_directions() {
    let dir = tempfile::tempdir().unwrap();
    let query = "SELECT ?s WHERE { ?s :p :o }";
    for (first, union, loaded) in [
        (true, false, 0),
        (false, true, 0),
        (false, true, 1),
        (false, false, 0),
        (false, false, 1),
    ] {
        let s = Store::open(
            dir.path(),
            StoreOptions {
                union_default_graph: union,
                ..Default::default()
            },
        )
        .unwrap();
        let rt = runtime(&s, Some(dir.path().to_owned()));
        if first {
            upd(&s, "INSERT DATA { GRAPH :g { :named :p :o } }");
            rt.put(&s, "union", ViewDef::table(q(query))).unwrap();
        }
        rt.round(&s);
        assert_eq!(rt.stats(&s).loaded, loaded, "union={union}");
        assert_eq!(
            read(&rt, &s, "union", None).unwrap(),
            oracle(&s, query, None)
        );
        rt.close(&s);
    }
}

#[test]
fn live_limits_span_datasets_and_release_after_failure_or_drop() {
    let a = Store::in_memory(StoreOptions::default());
    let b = Store::in_memory(StoreOptions::default());
    let opts = RuntimeOptions {
        max_live: 2,
        max_live_per_principal: 1,
        ..Default::default()
    };
    let ra = Runtime::open(None, a.dataset_id(), opts.clone());
    let rb = runtime(&b, None);
    rb.set_options(opts.clone());
    let user = |name: &str| LiveOptions {
        principal: Some(name.to_owned()),
        ..Default::default()
    };
    let query = q(TEAM_SIZES);
    let first = ra.live(&a, &query, None, &user("one")).unwrap();
    assert!(rb.subscribe(&b, &query, None, &user("one"), true).is_err());
    assert!(
        rb.live(
            &b,
            &query,
            None,
            &LiveOptions {
                max_memory_bytes: Some(1),
                ..user("two")
            }
        )
        .is_err()
    );
    let second = rb.subscribe(&b, &query, None, &user("two"), true).unwrap();
    assert_eq!((ra.live_count(), rb.live_count()), (1, 1));
    for (rt, s) in [(&ra, &a), (&rb, &b)] {
        assert!(rt.live(s, &query, None, &user("three")).is_err());
        assert!(rt.live(s, &query, None, &LiveOptions::default()).is_err());
    }
    let independent = runtime(&a, None);
    assert!(independent.live(&a, &query, None, &user("one")).is_ok());
    drop(first);
    assert!(rb.live(&b, &query, None, &user("one")).is_ok());
    drop(second);
    assert_eq!((ra.live_count(), rb.live_count()), (0, 0));
}

#[test]
fn extended_views_reject_legacy_downgrades_and_unknown_versions() {
    let mut def = ViewDef::table(q(TEAM_SIZES));
    def.keep_commits = 32;
    def.branches = vec!["main".into(), "dev*".into()];
    for pause in [None, Some(super::views::Paused::now("restored"))] {
        let bytes = super::views::to_bytes(&def, pause.as_ref()).unwrap();
        let mut value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["format"], 3);
        let (read, paused) = super::views::parse("view.json", &bytes).unwrap();
        assert_eq!(def, read);
        assert_eq!(pause.is_some(), paused.is_some());
        for version in [1, 2, 4, 99] {
            value["format"] = version.into();
            assert!(
                super::views::parse("view.json", &serde_json::to_vec(&value).unwrap()).is_err()
            );
        }
    }
}

#[test]
fn service_view_witness_and_why_follow_retractions() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    for (name, query) in [
        ("teams", "SELECT ?who WHERE { ?who org:memberOf :t1 }"),
        (
            "facts",
            "CONSTRUCT { ?who :team :t1 } WHERE { ?who org:memberOf :t1 }",
        ),
    ] {
        let mut def = ViewDef::table(q(query));
        def.provenance = super::views::Provenance::Why;
        rt.put(&s, name, def).unwrap();
    }
    let opts = QueryOptions {
        views: Some(rt.clone()),
        ..Default::default()
    };
    for n in [2, 1] {
        rt.round(&s);
        let result = |service: &str| {
            let text = q(&format!(
                "PREFIX view: <urn:x-sparkles:view#> SELECT ?s ?p ?o WHERE {{ SERVICE view:{service} ; view:witness ?w ; view:supportSubject ?s ; view:supportPredicate ?p ; view:supportObject ?o }} }}"
            ));
            sparql::query(s.snapshot(), &text, &opts)
                .unwrap()
                .test_application_rows()
                .len()
        };
        assert_eq!(result(r#"read { [] view:name "teams" ; view:bind ?who"#), n);
        assert_eq!(
            result(r#"why { [] view:name "facts" ; view:triple <<( :a :team :t1 )>>"#),
            n - 1
        );
        if n == 2 {
            upd(&s, "DELETE DATA { :a org:memberOf :t1 }");
        }
    }
}

#[test]
fn graph_blank_nodes_are_stable_over_distinct_solutions() {
    let s = Store::in_memory(StoreOptions::default());
    let evaluate = |name: &str| {
        let query = sparql::parse_query(
            "CONSTRUCT { [] <urn:p> ?o } WHERE { VALUES ?o { 1 1 2 } }",
            None,
            &[],
        )
        .unwrap();
        let mut c = super::Circuit::new(super::compile::compile_graph(&query, name).unwrap(), None);
        c.build(s.snapshot(), &sparkles_core::task::Control::none())
            .unwrap();
        let rows = rows_of(&c.rows());
        assert_eq!(rows.len(), 2);
        assert!(
            rows.iter()
                .all(|r| r.starts_with(&format!("urn:x-sparkles:view:{name}:")))
        );
        rows
    };
    assert_eq!(evaluate("a"), evaluate("a"));
    assert_ne!(evaluate("a"), evaluate("b"));
}

#[test]
fn keep_commits_rewinds_each_commit_of_one_view_pass() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    for (name, keep) in [("long", 32), ("short", 2)] {
        let mut def = ViewDef::table(q(TEAM_SIZES));
        def.keep_commits = keep;
        rt.put(&s, name, def).unwrap();
    }
    rt.round(&s);
    upd(&s, "INSERT DATA { :z org:memberOf :t1 }");
    let at = s.snapshot().commit;
    upd(&s, "DELETE DATA { :z org:memberOf :t1 }");
    for i in 0..20 {
        upd(&s, &format!("INSERT DATA {{ :n{i} org:memberOf :t3 }}"));
    }
    rt.round(&s);
    let rewind = |name| {
        rt.read(&ViewRead {
            name,
            at,
            snap: None,
            allow_stale: false,
            caller: None,
            deadline: None,
            aggregate_errors: None,
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: None,
        })
    };
    assert_eq!(rows_of(&rewind("long").unwrap().rows), ["t1 3", "t2 1"]);
    assert!(rewind("short").is_err());
}

#[test]
fn parallel_view_join_partitions_large_insertions_and_retractions() {
    let s = Store::in_memory(StoreOptions::default());
    let rt = Runtime::open(
        None,
        s.dataset_id(),
        RuntimeOptions {
            pass_pool: super::ViewPool::new(2.try_into().unwrap()),
            ..Default::default()
        },
    );
    rt.set_host(Arc::new(OpenHost));
    for (name, pattern) in [
        ("left", "?s :match ?o . VALUES ?o { :v1 :v2 }"),
        ("right", "VALUES ?o { :v1 :v2 } ?s :match ?o"),
    ] {
        rt.put(
            &s,
            name,
            ViewDef::table(q(&format!("SELECT ?s WHERE {{ {pattern} }}"))),
        )
        .unwrap();
    }
    rt.round(&s);
    use std::fmt::Write;
    let mut triples = String::new();
    for i in 0..10_002 {
        writeln!(&mut triples, ":s{i} :match :v{} .", i % 3).unwrap();
    }
    for (action, expected) in [("INSERT", 6668), ("DELETE", 0)] {
        upd(&s, &format!("{action} DATA {{ {triples} }}"));
        rt.round(&s);
        let rows = read(&rt, &s, "left", None).unwrap();
        assert_eq!(rows.len(), expected);
        assert_eq!(rows, read(&rt, &s, "right", None).unwrap());
    }
}

#[test]
fn keep_commits_does_not_merge_a_cancellation_after_sampling_head() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let mut def = ViewDef::table(q(TEAM_SIZES));
    def.keep_commits = 3;
    rt.put(&s, "teams", def).unwrap();
    rt.round(&s);
    upd(&s, "INSERT DATA { :z org:memberOf :t1 }");
    let at = s.snapshot().commit;
    s.set_failpoint(
        "view-retention-sampled",
        Some(Arc::new(|s| {
            s.set_failpoint("view-retention-sampled", None);
            upd(s, "DELETE DATA { :z org:memberOf :t1 }");
        })),
    );
    rt.round(&s);
    assert_eq!(s.snapshot().commit, at + 1);
    let rewind = rt
        .read(&ViewRead {
            name: "teams",
            at,
            snap: None,
            allow_stale: false,
            caller: None,
            deadline: None,
            aggregate_errors: None,
            memory_parent: None,
            memory_pool: None,
            max_memory_bytes: None,
        })
        .unwrap();
    assert_eq!(rows_of(&rewind.rows), ["t1 3", "t2 1"]);
}

#[test]
fn named_witness_flags_omitted_absence_premises() {
    let s = Store::in_memory(StoreOptions::default());
    load(&s);
    let rt = runtime(&s, None);
    let opts = QueryOptions {
        views: Some(rt.clone()),
        ..Default::default()
    };
    for op in ["MINUS", "OPTIONAL"] {
        let mut def = ViewDef::table(q(&format!(
            "SELECT ?who WHERE {{ ?who org:memberOf :t1 {op} {{ ?who :missing ?x }} }}"
        )));
        def.provenance = super::views::Provenance::Why;
        rt.put(&s, op, def).unwrap();
        rt.round(&s);
        let query = q(&format!(
            r#"PREFIX view: <urn:x-sparkles:view#> SELECT ?incomplete WHERE {{ SERVICE view:read {{ [] view:name "{op}" ; view:bind ?who ; view:witness ?w ; view:witnessesTruncated ?incomplete }} }}"#
        ));
        let rows = sparql::query(s.snapshot(), &query, &opts)
            .unwrap()
            .test_application_rows();
        assert_eq!(rows.len(), 2, "{op}");
        assert!(rows.iter().all(|r| show(&r[0]) == "true"), "{op}: {rows:?}");
    }
}

#[test]
fn witness_expansion_charges_projected_out_large_literals() {
    let s = Store::in_memory(StoreOptions::default());
    upd(
        &s,
        &format!(r#"INSERT DATA {{ :s :p "{}" }}"#, "x".repeat(1 << 20)),
    );
    let query = sparql::parse_query(&q("SELECT ?s WHERE { ?s :p ?o }"), None, &[]).unwrap();
    let mut c = super::Circuit::new(super::compile(&query, None).unwrap(), None);
    c.set_provenance(super::Provenance::why()).unwrap();
    let ctl = sparkles_core::task::Control::none();
    c.build(s.snapshot(), &ctl).unwrap();
    c.set_local_limit(Some(c.bytes() + 65536));
    assert!(matches!(
        c.visit_support(&ctl, |_, _, _, _| panic!("unadmitted literal")),
        Err(sparkles_core::Error::BudgetExceeded(_))
    ));
    c.set_local_limit(None);
    let mut visited = 0;
    c.visit_support(&ctl, |_, _, _, facts| {
        visited += facts.len();
        Ok(())
    })
    .unwrap();
    assert_eq!(visited, 1);
}
