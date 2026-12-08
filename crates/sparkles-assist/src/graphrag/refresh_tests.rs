use super::*;
use crate::graphrag::settings::is_guarded;
use crate::graphrag::state::{BuildRecord, StoredCommunity};
use oxrdf::NamedOrBlankNode;

fn state() -> BuildState {
    BuildState {
        last_build: Some(BuildRecord {
            source_commit: 1,
            branch: "main".into(),
            finished_at: String::new(),
            communities: vec![StoredCommunity {
                depth: 0,
                iri: "urn:c".into(),
                parent: None,
                members: vec!["<http://ex/a>".into(), "<http://ex/b>".into()],
                report: None,
                facts: (0..10).collect(),
                policy: false,
                pairs: None,
            }],
            pending: Vec::new(),
            tokens: 0,
            reports_graph: String::new(),
            footprint: String::new(),
            policy: None,
            pairs: Vec::new(),
        }),
        ..Default::default()
    }
}

fn iri(s: &str) -> oxrdf::NamedNode {
    oxrdf::NamedNode::new(s).unwrap()
}

#[test]
fn evidence_history_skips_a_large_unrelated_memory_commit() {
    let store = sparkles::store::Store::in_memory(Default::default());
    store
        .set_retention(sparkles::history::Retention {
            keep_commits: Some(5),
            ..Default::default()
        })
        .unwrap();
    let mut txn = store.write();
    let s = txn.intern(&iri("urn:s").into()).unwrap();
    let p = txn.intern(&iri("urn:p").into()).unwrap();
    let unrelated = txn.intern(&iri("urn:unrelated").into()).unwrap();
    let decisions = txn.intern(&iri("urn:decisions").into()).unwrap();
    txn.insert([s, p, sparkles::id::Id::from_i64(-1).unwrap(), decisions])
        .unwrap();
    txn.commit().unwrap();
    let after = store.head_commit().seq;
    let mut txn = store.write();
    for n in 0..200_001 {
        txn.insert([s, p, sparkles::id::Id::from_i64(n).unwrap(), unrelated])
            .unwrap();
    }
    txn.commit().unwrap();
    let head = store.head_commit().seq;
    assert!(!evidence_changed(
        &store,
        "urn:decisions",
        "urn:supports",
        &[],
        after,
        head,
    ));
    let mut txn = store.write();
    txn.insert([s, p, sparkles::id::Id::from_i64(0).unwrap(), decisions])
        .unwrap();
    txn.commit().unwrap();
    assert!(evidence_changed(
        &store,
        "urn:decisions",
        "urn:supports",
        &[],
        head,
        store.head_commit().seq,
    ));
}

#[test]
fn a_community_is_due_when_its_changed_facts_reach_the_fraction() {
    let st = state();
    let mut c = Counter::new(&st, &GraphragSettings::default());
    let a = NamedOrBlankNode::NamedNode(iri("http://ex/a"));
    let lit = Term::Literal(oxrdf::Literal::new_simple_literal("x"));
    assert_eq!(c.change(&a, "<http://ex/name>", &lit), None);
    assert_eq!(c.verdict(0.2), None);
    assert_eq!(c.change(&a, "<http://ex/name>", &lit), None);
    assert!(
        c.verdict(0.2)
            .is_some_and(|r| r.starts_with("2 of the 10 facts"))
    );
    // rdf:type, excluded predicates and blank objects are not facts of a report
    let mut c = Counter::new(&st, &GraphragSettings::default());
    let blank = Term::BlankNode(oxrdf::BlankNode::default());
    c.change(&a, RDF_TYPE, &Term::NamedNode(iri("http://ex/T")));
    c.change(&a, "<http://ex/p>", &blank);
    assert_eq!(c.verdict(0.1), None);
}

#[test]
fn an_entity_joining_a_community_is_due() {
    let st = state();
    let mut c = Counter::new(&st, &GraphragSettings::default());
    let a = NamedOrBlankNode::NamedNode(iri("http://ex/a"));
    assert!(
        c.change(
            &a,
            "<http://ex/knows>",
            &Term::NamedNode(iri("http://ex/new"))
        )
        .is_some_and(|r| r.contains("http://ex/new"))
    );
    // an edge between members, or between two unknown entities, joins nobody
    assert_eq!(
        c.change(
            &a,
            "<http://ex/knows>",
            &Term::NamedNode(iri("http://ex/b"))
        ),
        None
    );
    let x = NamedOrBlankNode::NamedNode(iri("http://ex/x"));
    assert_eq!(
        c.change(
            &x,
            "<http://ex/knows>",
            &Term::NamedNode(iri("http://ex/y"))
        ),
        None
    );
}

/// The counts of the feed-based counter after commit `after`, per community.
fn feed_counter(
    s: &sparkles::store::Store,
    st: &BuildState,
    settings: &GraphragSettings,
    after: u64,
) -> Vec<usize> {
    let mut counter = Counter::new(st, settings);
    let page = s.changes(after, &ChangesOptions::default()).unwrap();
    for c in &page.commits {
        assert!(c.complete());
        for (_, q) in c.iter() {
            let GraphName::NamedNode(g) = &q.graph_name else {
                continue;
            };
            if is_guarded(g.as_str()) || !super::super::projection::named(settings, g.as_str()) {
                continue;
            }
            counter.change(&q.subject, &q.predicate.to_string(), &q.object);
        }
    }
    counter.changed
}

/// An accumulator on an internal circuit (spec F13 §3.6) counts what the feed-based
/// counter of step 1 counts for every community, through churn across commits, a
/// replacement within one commit and deletion-only commits, whether the runtime
/// follows each commit or applies a run of them (ROADMAP item 414).
#[test]
fn an_internal_accumulator_counts_as_the_feed_counter_does() {
    use sparkles::incr::{InternalAccess, InternalSpec, OpenHost, Runtime};
    use sparkles::io::{RdfFormat, Source};
    let mut settings = GraphragSettings::default();
    settings.projection.graphs = vec!["urn:g:*".into()];
    let st = state();
    // the facts of each subject in the projection's graphs, as the counter reads
    // them: neither rdf:type nor a blank or triple object
    let query = format!(
        "SELECT ?s ?g ?p ?o WHERE {{ GRAPH ?g {{ ?s ?p ?o }} \
             FILTER(STRSTARTS(STR(?g), \"urn:g:\") && ?p != {RDF_TYPE} \
             && (isIRI(?o) || isLiteral(?o))) }}"
    );
    let workloads: [&[&str]; 3] = [
        // churn: facts added by one commit and removed by a later one
        &[
            "INSERT DATA { GRAPH <urn:g:a> { <http://ex/a> <http://ex/p> 1 } }",
            "DELETE DATA { GRAPH <urn:g:a> { <http://ex/a> <http://ex/p> 1 } }",
            "INSERT DATA { GRAPH <urn:g:a> { <http://ex/b> <http://ex/p> 2 . <http://ex/x> <http://ex/p> 3 } }",
            "DELETE DATA { GRAPH <urn:g:a> { <http://ex/b> <http://ex/p> 2 } }",
        ],
        // replacements within one commit
        &[
            "DELETE { GRAPH <urn:g:a> { <http://ex/a> <http://ex/name> \"A\" } } \
                 INSERT { GRAPH <urn:g:a> { <http://ex/a> <http://ex/name> \"A2\" } } WHERE {}",
            "DELETE { GRAPH <urn:g:a> { <http://ex/b> <http://ex/name> \"B\" } } \
                 INSERT { GRAPH <urn:g:b> { <http://ex/b> <http://ex/name> \"B\" } } WHERE {}",
        ],
        // deletions only, with changes outside the projection and of non-facts
        &[
            "DELETE DATA { GRAPH <urn:g:a> { <http://ex/a> <http://ex/age> 30 } }",
            "DELETE DATA { GRAPH <urn:g:a> { <http://ex/b> <http://ex/age> 40 . <http://ex/a> a <http://ex/T> } }",
            "DELETE DATA { GRAPH <urn:other> { <http://ex/a> <http://ex/age> 1 } }",
        ],
    ];
    for (n, workload) in workloads.iter().enumerate() {
        for per_commit in [true, false] {
            let s = sparkles::store::Store::in_memory(Default::default());
            s.load(&[Source::from_bytes(
                b"<urn:g:a> { <http://ex/a> <http://ex/name> \"A\" ; <http://ex/age> 30 ; a <http://ex/T> . \
                      <http://ex/b> <http://ex/name> \"B\" ; <http://ex/age> 40 . } \
                      <urn:other> { <http://ex/a> <http://ex/age> 1 . }"
                    .to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
            let rt = Runtime::open(None, s.dataset_id(), Default::default());
            rt.set_host(Arc::new(OpenHost));
            let c = rt
                .attach_internal(
                    &s,
                    InternalSpec::accumulator("graphrag-refresh", query.clone(), ["s"]),
                    InternalAccess::everything(),
                )
                .unwrap();
            let after = s.head_commit().seq;
            let opts = sparkles::sparql::QueryOptions::default();
            for u in workload.iter() {
                sparkles::sparql::update::update(&s, u, &opts).unwrap();
                if per_commit {
                    rt.round(&s);
                }
            }
            rt.round(&s);
            let counts = c.counts(after).unwrap();
            assert!(counts.complete(), "{counts:?}");
            // the counts per subject, totalled per community as the counter does
            let counter = Counter::new(&st, &settings);
            let mut got = vec![0usize; counter.index.communities.len()];
            for (key, n) in &counts.keys {
                let Some(Term::NamedNode(sub)) = &key[0] else {
                    continue;
                };
                for &i in counter
                    .index
                    .of
                    .get(sub.to_string().as_str())
                    .into_iter()
                    .flatten()
                {
                    got[i] += *n as usize;
                }
            }
            let want = feed_counter(&s, &st, &settings, after);
            assert!(want.iter().any(|&n| n > 0), "workload {n} changes facts");
            assert_eq!(got, want, "workload {n}, per commit: {per_commit}");
        }
    }
}

#[test]
fn graphrag_commits_alone_change_no_source() {
    use sparkles::io::{RdfFormat, Source};
    let s = sparkles::store::Store::in_memory(Default::default());
    let load = |t: &str| {
        s.load(&[Source::from_bytes(
            t.as_bytes().to_vec(),
            RdfFormat::TriG,
            None,
        )])
        .unwrap();
    };
    load("<urn:g:a> { <http://ex/a> <http://ex/p> <http://ex/b> . }");
    let after = s.head_commit().seq;
    assert!(!source_changed(&s, after));
    let opts = sparkles::sparql::QueryOptions::default();
    sparkles::sparql::update::update_as(
        &s,
        "INSERT DATA { GRAPH <urn:x-sparkles:graphrag:reports> { <http://ex/r> <http://ex/p> 1 } }",
        &opts,
        CommitKind::Graphrag,
    )
    .unwrap();
    assert!(
        !source_changed(&s, after),
        "a GraphRAG commit is not a source change"
    );
    load("<urn:g:a> { <http://ex/a> <http://ex/p> <http://ex/c> . }");
    assert!(source_changed(&s, after));
}

#[test]
fn pending_communities_and_failures_are_retried_without_a_commit() {
    let d = Duration::from_secs(10);
    let t0 = Instant::now();
    let mut w = Watch::default();
    assert!(!w.wants_check(5, t0, d, 100));
    assert!(w.wants_check(5, t0 + d, d, 100));
    w.checked();
    // pending communities: once per day, with no new commit
    w.has_pending = true;
    w.retried_day = Some(100);
    assert!(!w.wants_check(5, t0 + d * 2, d, 100));
    assert!(w.wants_check(5, t0 + d * 2, d, 101));
    // a backoff holds back the pending retry and new commits alike
    w.failed(t0, d);
    assert!(!w.wants_check(5, t0 + d, d, 101));
    assert!(!w.wants_check(6, t0 + d, d, 101));
    assert!(w.wants_check(6, t0 + d * 2, d, 101));
    w.checked();
    w.failures = 0;
    w.has_pending = false;
    // a failure is retried after a doubling backoff
    w.failed(t0, d);
    assert!(!w.wants_check(5, t0 + d, d, 101));
    assert!(w.wants_check(5, t0 + d * 2, d, 101));
    w.checked();
    w.failed(t0, d);
    assert!(!w.wants_check(5, t0 + d * 3, d, 101));
    assert!(w.wants_check(5, t0 + d * 4, d, 101));
    for _ in 0..10 {
        w.failed(t0, d);
    }
    assert_eq!(w.retry_at, Some(t0 + d * 64));
}

/// A private check that fails backs off on its own, and never holds back the loop's
/// other triggers.
#[test]
fn private_checks_back_off_on_their_own() {
    let d = Duration::from_secs(10);
    let t0 = Instant::now();
    let mut w = Watch::default();
    assert!(!w.private.ready(t0));
    w.private.due = true;
    assert!(w.private.ready(t0));
    w.private.failed(t0, d);
    assert!(!w.private.ready(t0 + d));
    assert!(w.private.ready(t0 + d * 2));
    assert_eq!(w.retry_at, None, "the loop's own backoff is untouched");
    assert!(!w.wants_check(5, t0, d, 100));
    assert!(w.wants_check(5, t0 + d, d, 100));
    w.private.failed(t0, d);
    assert!(!w.private.ready(t0 + d * 3));
    assert!(w.private.ready(t0 + d * 4));
    w.private.done();
    assert!(!w.private.ready(t0 + d * 4));
    assert_eq!(w.private.failures, 0);
}

/// Only a refresh that ended well clears a due private check, and refreshes that
/// keep failing back off further each time.
#[test]
fn a_due_check_waits_for_a_refresh_that_ends_well() {
    let d = Duration::from_secs(10);
    let t0 = Instant::now();
    for (state, cleared) in [
        (Some(task_state::DONE), true),
        (Some(task_state::CANCELLED), false),
        (Some(task_state::FAILED), false),
        (None, false),
    ] {
        let mut w = Watch {
            task: Some("t".into()),
            ..Default::default()
        };
        w.private.due = true;
        assert!(!w.follow(state, 5, t0, d), "{state:?}");
        assert_eq!(w.private.due, !cleared, "{state:?}");
        assert_eq!(w.task, None);
    }
    let mut w = Watch {
        task: Some("t".into()),
        ..Default::default()
    };
    assert!(w.follow(Some(task_state::RUNNING), 5, t0, d));
    assert!(w.task.is_some());
    // consecutive failures, with no reset between them, double the backoff
    let mut w = Watch::default();
    w.follow(Some(task_state::FAILED), 5, t0, d);
    assert_eq!(w.retry_at, Some(t0 + d * 2));
    w.follow(Some(task_state::FAILED), 5, t0, d);
    assert_eq!(w.retry_at, Some(t0 + d * 4));
}

/// A feed that cannot count the changes makes a check due once per head.
#[test]
fn an_uncountable_feed_is_checked_once_per_head() {
    let mut p = Private::default();
    p.uncounted(7);
    assert!(p.due);
    p.done();
    p.covered = Some(7);
    p.uncounted(7);
    assert!(!p.due, "the check already covered head 7");
    p.uncounted(8);
    assert!(p.due);
}

#[test]
fn a_check_is_due_after_the_debounce_or_ten_periods() {
    let d = Duration::from_secs(10);
    let t0 = Instant::now();
    let mut w = Watch::default();
    // first sight waits one debounce
    assert!(!w.due(5, t0, d));
    assert!(w.due(5, t0 + d, d));
    w.checked();
    assert!(!w.due(5, t0 + d * 2, d));
    // commits keep coming: due after ten periods at the latest
    let start = t0 + d * 3;
    for i in 0..10 {
        assert!(!w.due(6 + i, start + Duration::from_secs(i * 9), d), "{i}");
    }
    assert!(w.due(16, start + d * 10, d));
}

/// `build_accumulator_query` + `Counter::apply_counts` match the reference feed
/// counter across single-graph, multi-graph UNION, wildcard-prefix, excluded-graph,
/// custom-exclude (`rdf:type` included), multi-community and entity-join workloads.
#[test]
fn accumulator_query_matches_feed_counter_across_projection_shapes() {
    use sparkles::incr::{InternalAccess, InternalSpec, OpenHost, Runtime};
    use sparkles::io::{RdfFormat, Source};

    let multi_state = BuildState {
        last_build: Some(BuildRecord {
            source_commit: 1,
            branch: "main".into(),
            finished_at: String::new(),
            communities: vec![
                StoredCommunity {
                    depth: 0,
                    iri: "urn:x-sparkles:graphrag:ds:0:c1".into(),
                    parent: None,
                    members: vec!["<http://ex/a>".into(), "<http://ex/b>".into()],
                    report: None,
                    facts: (0..10).collect(),
                    policy: false,
                    pairs: None,
                },
                StoredCommunity {
                    depth: 0,
                    iri: "urn:x-sparkles:graphrag:ds:0:c2".into(),
                    parent: None,
                    members: vec!["<http://ex/c>".into(), "<http://ex/d>".into()],
                    report: None,
                    facts: (0..10).collect(),
                    policy: false,
                    pairs: None,
                },
            ],
            pending: Vec::new(),
            tokens: 0,
            reports_graph: String::new(),
            footprint: String::new(),
            policy: None,
            pairs: Vec::new(),
        }),
        ..Default::default()
    };

    struct Shape<'a> {
        label: &'a str,
        graphs: &'a [&'a str],
        exclude: &'a [&'a str],
        output: Option<&'a str>,
        excluded_graphs: &'a [&'a str],
    }
    let shapes = [
        Shape {
            label: "single-exact",
            graphs: &["urn:g:a"],
            exclude: &["http://www.w3.org/1999/02/22-rdf-syntax-ns#type"],
            output: None,
            excluded_graphs: &[],
        },
        Shape {
            label: "multi-exact-union",
            graphs: &["urn:g:a", "urn:g:b"],
            exclude: &[
                "http://www.w3.org/1999/02/22-rdf-syntax-ns#type",
                "http://ex/ignored",
            ],
            output: None,
            excluded_graphs: &[],
        },
        Shape {
            label: "wildcard-with-policy-extra",
            graphs: &["urn:g:*"],
            exclude: &["http://www.w3.org/1999/02/22-rdf-syntax-ns#type"],
            output: Some("urn:ev:out"),
            excluded_graphs: &["urn:g:excluded"],
        },
        Shape {
            label: "rdf-type-not-excluded",
            graphs: &["urn:g:a", "urn:g:b"],
            exclude: &["http://ex/ignored"],
            output: None,
            excluded_graphs: &[],
        },
    ];

    let updates: &[&str] = &[
        // insertions & deletions across both communities
        "INSERT DATA { GRAPH <urn:g:a> { <http://ex/a> <http://ex/p> 1 . <http://ex/c> <http://ex/p> 2 } }",
        "DELETE DATA { GRAPH <urn:g:a> { <http://ex/a> <http://ex/p> 1 } }",
        // replacement within one commit and cross-graph move
        "DELETE { GRAPH <urn:g:a> { <http://ex/b> <http://ex/name> \"B\" } } \
             INSERT { GRAPH <urn:g:b> { <http://ex/b> <http://ex/name> \"B2\" } } WHERE {}",
        // add+delete same quad in one commit (net 0)
        "INSERT DATA { GRAPH <urn:g:a> { <http://ex/d> <http://ex/tmp> 9 } } ; \
             DELETE DATA { GRAPH <urn:g:a> { <http://ex/d> <http://ex/tmp> 9 } }",
        // ignored predicate, guarded graph, excluded graph, self-loop, blank object
        "INSERT DATA { \
               GRAPH <urn:g:a> { <http://ex/a> <http://ex/ignored> 1 . <http://ex/a> <http://ex/self> <http://ex/a> . <http://ex/a> <http://ex/bn> _:b1 } \
               GRAPH <urn:x-sparkles:graphrag:reports> { <http://ex/a> <http://ex/p> 99 } \
               GRAPH <urn:g:excluded> { <http://ex/a> <http://ex/p> 99 } \
               GRAPH <urn:ev:out> { <http://ex/c> <http://ex/outProp> \"ok\" } \
             }",
        // rdf:type on a known member to another known member (never counts as a fact)
        "INSERT DATA { GRAPH <urn:g:a> { <http://ex/a> a <http://ex/b> } }",
    ];

    for Shape {
        label,
        graphs,
        exclude,
        output,
        excluded_graphs,
    } in shapes
    {
        let mut settings = GraphragSettings::default();
        settings.projection.graphs = graphs.iter().map(|s| s.to_string()).collect();
        settings.projection.exclude = exclude.iter().map(|s| s.to_string()).collect();
        let excl_set: BTreeSet<String> = excluded_graphs.iter().map(|s| s.to_string()).collect();
        let extra = super::super::projection::Extra {
            output,
            excluded: (!excl_set.is_empty()).then_some(&excl_set),
        };
        let (query, keys) = build_accumulator_query(&settings, &extra).unwrap();

        for per_commit in [true, false] {
            let s = sparkles::store::Store::in_memory(Default::default());
            s.load(&[Source::from_bytes(
                b"<urn:g:a> { <http://ex/a> <http://ex/name> \"A\" . <http://ex/b> <http://ex/name> \"B\" . } \
                      <urn:g:b> { <http://ex/c> <http://ex/name> \"C\" . }"
                    .to_vec(),
                RdfFormat::TriG,
                None,
            )])
            .unwrap();
            let rt = Runtime::open(None, s.dataset_id(), Default::default());
            rt.set_host(Arc::new(OpenHost));
            let c = rt
                .attach_internal(
                    &s,
                    InternalSpec::accumulator(CIRCUIT_ID, query.clone(), keys.clone()),
                    InternalAccess::everything(),
                )
                .unwrap();
            let after = s.head_commit().seq;
            let opts = sparkles::sparql::QueryOptions::default();
            for u in updates {
                sparkles::sparql::update::update(&s, u, &opts).unwrap();
                if per_commit {
                    rt.round(&s);
                }
            }
            rt.round(&s);
            let counts = c.counts(after).unwrap();
            assert!(counts.complete(), "{label}: {counts:?}");

            let mut acc_counter = Counter::new(&multi_state, &settings);
            let acc_joined = acc_counter.apply_counts(&counts);

            let mut ref_counter = Counter::new(&multi_state, &settings);
            let mut ref_joined = None;
            let page = s.changes(after, &ChangesOptions::default()).unwrap();
            for commit in &page.commits {
                for (_, q) in commit.iter() {
                    let GraphName::NamedNode(g) = &q.graph_name else {
                        continue;
                    };
                    if !extra.reads(&settings, g.as_str()) {
                        continue;
                    }
                    if let Some(j) =
                        ref_counter.change(&q.subject, &q.predicate.to_string(), &q.object)
                        && ref_joined.is_none()
                    {
                        ref_joined = Some(j);
                    }
                }
            }
            assert_eq!(acc_joined, ref_joined, "{label} per_commit={per_commit}");
            assert_eq!(
                acc_counter.changed, ref_counter.changed,
                "{label} per_commit={per_commit}"
            );
            assert!(
                acc_counter.changed.iter().any(|&n| n > 0),
                "{label} should observe changed facts"
            );
        }
    }

    // Verify entity joining in both directions (`member -> new` and `new -> member`),
    // and that `unknown -> unknown` does not trigger a join.
    for (update, want_join) in [
        (
            "INSERT DATA { GRAPH <urn:g:a> { <http://ex/a> <http://ex/knows> <http://ex/new1> } }",
            Some("<http://ex/new1> joined a community"),
        ),
        (
            "INSERT DATA { GRAPH <urn:g:a> { <http://ex/new2> <http://ex/knows> <http://ex/c> } }",
            Some("<http://ex/new2> joined a community"),
        ),
        (
            "INSERT DATA { GRAPH <urn:g:a> { <http://ex/u1> <http://ex/knows> <http://ex/u2> } }",
            None,
        ),
    ] {
        let mut settings = GraphragSettings::default();
        settings.projection.graphs = vec!["urn:g:a".into()];
        let (query, keys) =
            build_accumulator_query(&settings, &super::super::projection::Extra::default())
                .unwrap();
        let s = sparkles::store::Store::in_memory(Default::default());
        let rt = Runtime::open(None, s.dataset_id(), Default::default());
        rt.set_host(Arc::new(OpenHost));
        let c = rt
            .attach_internal(
                &s,
                InternalSpec::accumulator(CIRCUIT_ID, query, keys),
                InternalAccess::everything(),
            )
            .unwrap();
        let after = s.head_commit().seq;
        sparkles::sparql::update::update(&s, update, &Default::default()).unwrap();
        rt.round(&s);
        let counts = c.counts(after).unwrap();
        assert!(counts.complete());
        let mut counter = Counter::new(&multi_state, &settings);
        assert_eq!(
            counter.apply_counts(&counts).as_deref(),
            want_join,
            "{update}"
        );
    }
}

/// Exact `urn:x-arq:*` graph IRIs must route through `GRAPH ?g` physical-name
/// filtering rather than `GRAPH <iri>`, staying stateless (no `Recompute` scan) and
/// never counting quads from unrelated named graphs or the default graph.
#[test]
fn accumulator_query_routes_arq_special_graphs_through_physical_filter() {
    use sparkles::incr::{InternalAccess, InternalSpec, OpenHost, Runtime};
    use sparkles::io::{RdfFormat, Source};

    let mut settings = GraphragSettings::default();
    settings.projection.graphs = vec![
        "urn:x-arq:UnionGraph".into(),
        "urn:x-arq:DefaultGraph".into(),
        "urn:x-arq:custom".into(),
    ];
    let (query, keys) =
        build_accumulator_query(&settings, &super::super::projection::Extra::default()).unwrap();
    assert!(
        query.contains("GRAPH ?g"),
        "urn:x-arq:* IRIs must use physical GRAPH ?g filter: {query}"
    );
    let s = sparkles::store::Store::in_memory(Default::default());
    s.load(&[Source::from_bytes(
        b"<urn:other> { <http://ex/a> <http://ex/name> \"A\" . } \
              <http://ex/a> <http://ex/def> \"D\" ."
            .to_vec(),
        RdfFormat::TriG,
        None,
    )])
    .unwrap();
    let rt = Runtime::open(None, s.dataset_id(), Default::default());
    rt.set_host(Arc::new(OpenHost));
    let c = rt
        .attach_internal(
            &s,
            InternalSpec::accumulator(CIRCUIT_ID, query, keys),
            InternalAccess::everything(),
        )
        .unwrap();
    assert_eq!(
        c.bytes(),
        0,
        "urn:x-arq:* filter path must compile statelessly with zero retained state"
    );
    let after = s.head_commit().seq;
    // Writes to unrelated named graphs and the default graph must NOT be counted
    // despite `urn:x-arq:UnionGraph` and `urn:x-arq:DefaultGraph` in projection.graphs.
    sparkles::sparql::update::update(
        &s,
        "INSERT DATA { \
               GRAPH <urn:unrelated> { <http://ex/a> <http://ex/p> \"u\" } \
               <http://ex/a> <http://ex/p> \"d\" \
             }",
        &Default::default(),
    )
    .unwrap();
    rt.round(&s);
    let counts = c.counts(after).unwrap();
    assert!(counts.complete());
    assert!(
        counts.keys.is_empty(),
        "unrelated named graph and default graph must not match ARQ aliases: {counts:?}"
    );
    // Writes to the physical named graph `<urn:x-arq:custom>` ARE counted.
    sparkles::sparql::update::update(
        &s,
        "INSERT DATA { GRAPH <urn:x-arq:custom> { <http://ex/a> <http://ex/p> \"hit\" } }",
        &Default::default(),
    )
    .unwrap();
    rt.round(&s);
    let counts = c.counts(after).unwrap();
    assert!(counts.complete());
    let st = state();
    let mut counter = Counter::new(&st, &settings);
    counter.apply_counts(&counts);
    assert_eq!(counter.changed, vec![1]);
}

/// Blank-node subjects are filtered out by `isIRI(?s)` so they never pollute the
/// bounded accumulator tally under either `rdf:type` exclusion setting.
#[test]
fn accumulator_query_excludes_blank_node_subjects_from_tally() {
    use sparkles::incr::{InternalAccess, InternalSpec, OpenHost, Runtime};

    for exclude in [
        vec!["http://www.w3.org/1999/02/22-rdf-syntax-ns#type".to_string()],
        Vec::new(),
    ] {
        let mut settings = GraphragSettings::default();
        settings.projection.graphs = vec!["urn:g:a".into()];
        settings.projection.exclude = exclude;
        let (query, keys) =
            build_accumulator_query(&settings, &super::super::projection::Extra::default())
                .unwrap();
        let s = sparkles::store::Store::in_memory(Default::default());
        let rt = Runtime::open(None, s.dataset_id(), Default::default());
        rt.set_host(Arc::new(OpenHost));
        let c = rt
            .attach_internal(
                &s,
                InternalSpec::accumulator(CIRCUIT_ID, query, keys),
                InternalAccess::everything(),
            )
            .unwrap();
        let after = s.head_commit().seq;
        sparkles::sparql::update::update(
            &s,
            "INSERT DATA { GRAPH <urn:g:a> { \
                   _:b1 <http://ex/name> \"anon\" . \
                   _:b2 <http://ex/knows> <http://ex/a> . \
                   _:b3 a <http://ex/Thing> \
                 } }",
            &Default::default(),
        )
        .unwrap();
        rt.round(&s);
        let counts = c.counts(after).unwrap();
        assert!(counts.complete());
        assert!(
            counts.keys.is_empty(),
            "blank-node subjects must not enter the accumulator tally: {counts:?}"
        );
    }
}

/// Exact graph lists compile to per-graph `UNION` up to 16 distinct IRIs (after
/// deduplication and `extra.output` insertion) and switch to `GRAPH ?g` at 17, while
/// both produce identical counts.
#[test]
fn accumulator_query_exact_graph_cutoff_at_16_and_17() {
    use sparkles::incr::{InternalAccess, InternalSpec, OpenHost, Runtime};

    // 15 unique graphs + 1 duplicate + 1 distinct extra.output => 16 unique IRIs (UNION).
    let mut settings16 = GraphragSettings::default();
    settings16.projection.graphs = (0..15).map(|i| format!("urn:g:{i}")).collect();
    settings16.projection.graphs.push("urn:g:0".into());
    let extra16 = super::super::projection::Extra {
        output: Some("urn:ev:out"),
        excluded: None,
    };
    let (q16, k16) = build_accumulator_query(&settings16, &extra16).unwrap();
    assert!(
        !q16.contains("GRAPH ?g") && q16.contains("UNION"),
        "16 distinct exact graphs should compile to per-graph UNION: {q16}"
    );

    // 16 unique graphs + 1 distinct extra.output => 17 unique IRIs (GRAPH ?g filter).
    let mut settings17 = GraphragSettings::default();
    settings17.projection.graphs = (0..16).map(|i| format!("urn:g:{i}")).collect();
    let extra17 = super::super::projection::Extra {
        output: Some("urn:ev:out"),
        excluded: None,
    };
    let (q17, k17) = build_accumulator_query(&settings17, &extra17).unwrap();
    assert!(
        q17.contains("GRAPH ?g"),
        "17 distinct exact graphs should compile to GRAPH ?g filter: {q17}"
    );

    let st = state();
    for (label, settings, query, keys) in [
        ("16-exact", &settings16, q16, k16),
        ("17-exact", &settings17, q17, k17),
    ] {
        let s = sparkles::store::Store::in_memory(Default::default());
        let rt = Runtime::open(None, s.dataset_id(), Default::default());
        rt.set_host(Arc::new(OpenHost));
        let c = rt
            .attach_internal(
                &s,
                InternalSpec::accumulator(CIRCUIT_ID, query, keys),
                InternalAccess::everything(),
            )
            .unwrap();
        let after = s.head_commit().seq;
        sparkles::sparql::update::update(
            &s,
            "INSERT DATA { \
                   GRAPH <urn:g:0> { <http://ex/a> <http://ex/p> \"1\" } \
                   GRAPH <urn:ev:out> { <http://ex/a> <http://ex/p> \"2\" } \
                   GRAPH <urn:outside> { <http://ex/a> <http://ex/p> \"3\" } \
                 }",
            &Default::default(),
        )
        .unwrap();
        rt.round(&s);
        let counts = c.counts(after).unwrap();
        assert!(counts.complete(), "{label}");
        let mut counter = Counter::new(&st, settings);
        counter.apply_counts(&counts);
        assert_eq!(counter.changed, vec![2], "{label}");
    }
}

/// A due check builds the membership index of a build once and reuses it while the
/// build's communities stay the same, and builds it again for a build whose members,
/// IRIs or fact digests differ, whatever its commit and time.
#[test]
fn a_due_check_reuses_the_membership_index_of_the_same_build() {
    let mut w = Watch::default();
    let st = state();
    let first = w.membership(&st);
    assert_eq!(w.membership_builds(), 1);
    // the same build read again from disk: equal content, new allocations
    let again = state();
    assert!(Arc::ptr_eq(&first, &w.membership(&again)));
    assert!(Arc::ptr_eq(&first, &w.membership(&again)));
    assert_eq!(w.membership_builds(), 1);
    // fields the index does not read leave it in place
    let mut later = state();
    {
        let b = later.last_build.as_mut().unwrap();
        b.finished_at = "2026-12-01T00:00:00Z".into();
        b.tokens = 99;
        b.pending = vec!["urn:x".into()];
    }
    assert!(Arc::ptr_eq(&first, &w.membership(&later)));
    assert_eq!(w.membership_builds(), 1);
    // a new build with a changed membership, IRI, digest count or community list,
    // including one at the same commit and second, gets a new index
    let edits: [fn(&mut BuildRecord); 6] = [
        |b| b.communities[0].members.push("<http://ex/c>".into()),
        |b| b.communities[0].members[1] = "<http://ex/z>".into(),
        |b| b.communities[0].iri = "urn:d".into(),
        |b| b.communities[0].facts.push(10),
        |b| b.communities[0].facts.clear(),
        |b| {
            let mut c = b.communities[0].clone();
            c.iri = "urn:e".into();
            b.communities.push(c);
        },
    ];
    let mut builds = 1;
    for (i, edit) in edits.iter().enumerate() {
        let mut changed = state();
        edit(changed.last_build.as_mut().unwrap());
        let m = w.membership(&changed);
        builds += 1;
        assert!(!Arc::ptr_eq(&first, &m), "edit {i}");
        assert_eq!(w.membership_builds(), builds, "edit {i}");
        assert!(Arc::ptr_eq(&m, &w.membership(&changed)), "edit {i}");
        assert_eq!(w.membership_builds(), builds, "edit {i}");
        // the counts over the kept index equal those over a new one
        let fresh = MembershipIndex::new(&changed);
        assert_eq!(m.communities, fresh.communities, "edit {i}");
        assert_eq!(m.of, fresh.of, "edit {i}");
    }
    // no build at all
    let none = BuildState::default();
    let m = w.membership(&none);
    assert!(m.communities.is_empty() && m.of.is_empty());
    assert!(Arc::ptr_eq(&m, &w.membership(&none)));
    assert!(!w.membership(&st).matches(&none));
}

/// A counter over a kept index starts at zero each time and totals as a new one does.
#[test]
fn a_kept_membership_index_counts_like_a_new_one() {
    let st = state();
    let mut w = Watch::default();
    let a = NamedOrBlankNode::NamedNode(iri("http://ex/a"));
    let lit = Term::Literal(oxrdf::Literal::new_simple_literal("x"));
    for _ in 0..3 {
        let mut kept = Counter::with_index(w.membership(&st), &GraphragSettings::default());
        let mut fresh = Counter::new(&st, &GraphragSettings::default());
        assert_eq!(kept.changed, vec![0]);
        for c in [&mut kept, &mut fresh] {
            c.change(&a, "<http://ex/name>", &lit);
            c.change(&a, "<http://ex/name>", &lit);
        }
        assert_eq!(kept.changed, fresh.changed);
        assert_eq!(kept.verdict(0.2), fresh.verdict(0.2));
        assert!(kept.verdict(0.2).is_some());
    }
    assert_eq!(w.membership_builds(), 1);
}

/// The due checks of every dataset keep their membership indexes under one budget: a
/// new index pushes out the least recently used one of another dataset, an index larger
/// than the budget is built for one check and not kept, and a dropped watch frees its
/// index.
#[test]
fn kept_membership_indexes_share_one_budget() {
    let st = state();
    let one = MembershipIndex::new(&st).bytes;
    assert!(one > 0);
    let cache = parking_lot::Mutex::new(MembershipCache::new(2 * one + one / 2));
    let (mut a, mut b, mut c) = (Watch::default(), Watch::default(), Watch::default());
    let ia = a.membership_in(&cache, &st);
    let ib = b.membership_in(&cache, &st);
    assert_eq!(cache.lock().used, 2 * one);
    // `a` is used again, which leaves `b` the least recently used
    assert!(Arc::ptr_eq(&ia, &a.membership_in(&cache, &st)));
    c.membership_in(&cache, &st);
    {
        let k = cache.lock();
        assert_eq!(k.entries.len(), 2);
        assert_eq!(k.used, 2 * one);
        assert!(!k.entries.contains_key(&b.membership.0));
    }
    // `b` builds its index again, which pushes out `a`
    let builds = b.membership_builds();
    let again = b.membership_in(&cache, &st);
    assert!(!Arc::ptr_eq(&ib, &again));
    assert_eq!(b.membership_builds(), builds + 1);
    assert!(!cache.lock().entries.contains_key(&a.membership.0));
    assert!(cache.lock().used <= 2 * one + one / 2);

    // an index over the budget serves one check and is not kept
    let tiny = parking_lot::Mutex::new(MembershipCache::new(one - 1));
    let mut d = Watch::default();
    let first = d.membership_in(&tiny, &st);
    let second = d.membership_in(&tiny, &st);
    assert!(!Arc::ptr_eq(&first, &second));
    assert_eq!(d.membership_builds(), 2);
    assert_eq!(tiny.lock().used, 0);
    assert!(tiny.lock().entries.is_empty());
    let fresh = MembershipIndex::new(&st);
    assert_eq!(first.communities, fresh.communities);
    assert_eq!(first.of, fresh.of);

    // a dropped watch frees what it kept in the shared cache
    let mut w = Watch::default();
    w.membership(&st);
    let owner = w.membership.0;
    assert!(MEMBERSHIP.lock().entries.contains_key(&owner));
    drop(w);
    assert!(!MEMBERSHIP.lock().entries.contains_key(&owner));
}

/// The membership index's estimate counts the buckets its map allocates for its
/// capacity, at least as many as the map's load factor needs, with the control bytes.
#[test]
fn the_membership_estimate_counts_the_map_buckets() {
    assert_eq!(map_buckets(0), 0);
    for c in [1usize, 3, 7, 8, 14, 28, 100, 1000, 1 << 20] {
        let b = map_buckets(c);
        assert!(b.is_power_of_two() && b * 7 / 8 >= c, "{c} -> {b}");
    }
    // A full table of `b` buckets reports `b * 7 / 8`, and that capacity maps back to
    // exactly `b` buckets, while one entry more needs the next table.
    for (c, b) in [
        (3usize, 4usize),
        (7, 8),
        (14, 16),
        (15, 32),
        (28, 32),
        (29, 64),
        (917_504, 1 << 20),
        (917_505, 1 << 21),
    ] {
        assert_eq!(map_buckets(c), b, "capacity {c}");
    }
    // The map's reported capacity maps back to the buckets it holds.
    for n in [1usize, 4, 8, 14, 15, 100, 5000] {
        let mut map: HashMap<u64, u64> = HashMap::new();
        map.reserve(n);
        let c = map.capacity();
        let b = map_buckets(c);
        assert!(b * 7 / 8 >= c && (b / 2) * 7 / 8 < c, "{n}: {c} -> {b}");
    }
    let st = state();
    let m = MembershipIndex::new(&st);
    let slot = std::mem::size_of::<(Arc<str>, Vec<usize>)>() + 1;
    assert!(m.bytes >= map_buckets(m.of.capacity()) * slot + MAP_GROUP_BYTES);
}
