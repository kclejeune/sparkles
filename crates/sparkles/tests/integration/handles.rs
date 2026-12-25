//! The handles of `Dataset` (spec P06 §4.5 to §4.12).

use sparkles::Dataset;
use sparkles::handles::{CommitRef, HistoryUpdate};
use sparkles::history::{At, Retention, SnapshotOptions};
use sparkles::io::RdfFormat;
use sparkles::task::{Cancel, Control, Progress};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const DATA: &str =
    "<http://ex.org/a> <http://ex.org/p> 1 .\n<http://ex.org/b> <http://ex.org/p> 2 .\n";

fn persistent() -> (tempfile::TempDir, Dataset) {
    let dir = tempfile::tempdir().unwrap();
    let ds = Dataset::open(dir.path().join("db")).unwrap();
    ds.load_str(DATA, RdfFormat::Turtle).unwrap();
    (dir, ds)
}

#[test]
fn snapshots_and_history() {
    let (_dir, ds) = persistent();
    let head = ds.head_commit().seq;
    let (s, created) = ds
        .snapshots()
        .create("before", &At::Head, &SnapshotOptions::default())
        .unwrap();
    assert!(created && s.seq == head);
    let (_, again) = ds
        .snapshots()
        .create("before", &At::Head, &SnapshotOptions::default())
        .unwrap();
    assert!(!again);
    assert_eq!(ds.snapshots().get("before").unwrap().seq, head);
    assert!(ds.snapshots().get("missing").is_none());
    assert_eq!(ds.snapshots().list().len(), 1);

    ds.update("INSERT DATA { <http://ex.org/c> <http://ex.org/p> 3 }")
        .unwrap();
    let h = ds.history();
    let c = h.commit(&CommitRef::Head).unwrap().unwrap();
    assert_eq!(c.commit.seq, head + 1);
    assert!(h.commit(&CommitRef::Seq(head + 5)).unwrap().is_none());
    assert_eq!("head".parse::<CommitRef>().unwrap(), CommitRef::Head);
    assert!("nonsense".parse::<CommitRef>().is_err());
    h.diff(
        &At::Snapshot("before".into()),
        &At::Head,
        &Default::default(),
    )
    .unwrap();
    assert_eq!(serde_json::to_value(&c).unwrap()["seq"], head + 1);
    assert!(ds.snapshots().delete("before").unwrap());
    assert!(!ds.snapshots().delete("before").unwrap());

    // a commit made on another thread wakes the waiter
    let seq = ds.head_commit().seq;
    assert_eq!(h.wait_for_commit(seq, Duration::from_millis(20)), None);
    let ds2 = ds.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(50));
        ds2.update("INSERT DATA { <http://ex.org/d> <http://ex.org/p> 4 }")
            .unwrap();
    });
    assert_eq!(
        h.wait_for_commit(seq, Duration::from_secs(10)),
        Some(seq + 1)
    );
    t.join().unwrap();
}

#[test]
fn settings_have_get_set_and_reset() {
    let (_dir, ds) = persistent();
    let quota = ds.settings().quota();
    let base = quota.get();
    quota.set(1 << 20).unwrap();
    assert_ne!(
        serde_json::to_value(quota.get()).unwrap(),
        serde_json::to_value(&base).unwrap()
    );
    quota.reset().unwrap();
    let after = quota.get();
    assert_eq!(after.max_bytes, base.max_bytes);
    assert_eq!(after.default_max_bytes, base.default_max_bytes);
    assert_eq!(after.source, base.source);

    let retention = ds.settings().retention();
    retention
        .set(HistoryUpdate {
            retention: Some(Retention {
                keep_commits: Some(5),
                ..Default::default()
            }),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(retention.get().retention.keep_commits, Some(5));
    retention.reset().unwrap();
    assert_eq!(retention.get().retention.keep_commits, None);

    let svc = ds.settings().service_cache();
    assert!(svc.get().unwrap().is_default());
    svc.set(sparkles::store::ServiceCacheSettings {
        disk: true,
        disk_mb: Some(2),
        ttl_seconds: Some(30),
    })
    .unwrap();
    let st = svc.status().unwrap();
    assert!(st.disk);
    assert_eq!((st.disk_capacity_bytes, st.ttl_seconds), (2 << 20, 30));
    svc.reset().unwrap();
    assert!(svc.get().unwrap().is_default());
    assert!(!svc.status().unwrap().disk);

    let describe = ds.settings().describe();
    describe.set(describe.get()).unwrap();
    describe.reset().unwrap();
    let compaction = ds.settings().compaction();
    compaction.set(compaction.get()).unwrap();
    compaction.reset().unwrap();
}

#[test]
fn compaction_reports_progress_and_cancels() {
    let (_dir, ds) = persistent();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s2 = seen.clone();
    let ctl = Control {
        progress: Progress::new(move |f, _| s2.lock().unwrap().push(f)),
        ..Control::none()
    };
    ds.compact_with(&Default::default(), &ctl).unwrap();
    let seen = seen.lock().unwrap().clone();
    assert!(seen.windows(2).all(|w| w[0] <= w[1]), "{seen:?}");
    assert_eq!(seen.last(), Some(&1.0));

    let cancel = Cancel::new();
    cancel.cancel();
    let ctl = Control {
        cancel,
        ..Control::none()
    };
    let before = ds.len();
    let e = ds.compact_with(&Default::default(), &ctl).unwrap_err();
    assert_eq!(e.code(), "cancelled");
    assert_eq!(ds.len(), before);
}

#[test]
fn stored_queries_run_with_parameters() {
    let ds = Dataset::memory();
    ds.load_str(DATA, RdfFormat::Turtle).unwrap();
    let def: sparkles::stored::Definition = serde_json::from_value(serde_json::json!({
        "query": "SELECT ?v WHERE { ?s <http://ex.org/p> ?v }",
        "parameters": {"s": {"type": "iri", "required": true}},
    }))
    .unwrap();
    ds.queries().put("by-s", def, Default::default()).unwrap();
    assert_eq!(ds.queries().list().len(), 1);
    let mut params = BTreeMap::new();
    params.insert("s".to_string(), serde_json::json!("http://ex.org/b"));
    let r = ds
        .queries()
        .run("by-s", &params, &Default::default())
        .unwrap();
    assert_eq!(r.table().len(), 1);
    let e = ds
        .queries()
        .run("by-s", &BTreeMap::new(), &Default::default())
        .err()
        .unwrap();
    assert_eq!(e.code(), "invalid");
    let e = ds
        .queries()
        .run("missing", &params, &Default::default())
        .err()
        .unwrap();
    assert_eq!(e.code(), "not-found");
    assert!(ds.queries().delete("by-s", None).unwrap());
}

#[test]
fn rdfs_setting_and_dataset_calls() {
    let (_dir, ds) = persistent();
    let rdfs = ds.reasoning().rdfs();
    assert!(rdfs.get().is_none());
    rdfs.set(sparkles::reasoning::rdfs::NewSchema::Graph(
        "default".into(),
    ))
    .unwrap();
    assert!(rdfs.get().is_some());
    rdfs.reset().unwrap();
    assert!(rdfs.get().is_none());

    ds.set_prefix("ex", "http://ex.org/").unwrap();
    assert!(ds.remove_prefix("ex").unwrap());
    assert!(!ds.remove_prefix("ex").unwrap());
    let (plan, _) = ds
        .explain("SELECT * WHERE { ?s ?p ?o }", &Default::default())
        .unwrap();
    assert!(!plan.is_empty());
    let mut out = Vec::new();
    assert_eq!(
        ds.dump_graph(
            oxrdf::GraphNameRef::DefaultGraph,
            &mut out,
            RdfFormat::NTriples
        )
        .unwrap(),
        2
    );
    ds.clear_cache();
    let r = ds
        .replace(
            sparkles::store::ReplaceTarget::Default,
            &[sparkles::io::Source::from_bytes(
                b"<http://ex.org/z> <http://ex.org/p> 9 .".to_vec(),
                RdfFormat::Turtle,
                None,
            )],
        )
        .unwrap();
    assert!(r.committed);
    assert_eq!(ds.len(), 1);
    assert_eq!(ds.clear().unwrap(), 1);
    assert!(ds.is_empty());
    assert!(ds.validation().guard().get().is_none());
}

#[cfg(feature = "backup")]
#[test]
fn backups_in_a_file_system_repository() {
    use sparkles::backup::{OpenEnv, RepoConfig};
    let (dir, ds) = persistent();
    let url = format!("file://{}", dir.path().join("repo").display());
    let cfg = RepoConfig::from_url("local", &url).unwrap();
    let repo = sparkles::backup::open(&cfg, &OpenEnv::default()).unwrap();
    sparkles::backup::blocking(&repo).test().unwrap();
    let backups = ds.backups(&repo);
    assert!(backups.list(&Default::default()).unwrap().is_empty());
    assert!(backups.get("missing").unwrap().is_none());
    assert!(!backups.delete("missing").unwrap());
    assert!(
        sparkles::backup::blocking(&repo)
            .locks()
            .unwrap()
            .is_empty()
    );
}

#[cfg(feature = "text")]
#[test]
fn text_search_marks_the_matches() {
    use sparkles::handles::TextSearch;
    let ds = Dataset::memory();
    ds.load_str(
        "<http://ex.org/a> <http://www.w3.org/2000/01/rdf-schema#label> \"red <fox> jumps\" .
         <http://ex.org/b> <http://www.w3.org/2000/01/rdf-schema#label> \"blue whale\" .",
        RdfFormat::Turtle,
    )
    .unwrap();
    let text = ds.indexes().text();
    assert!(!text.enabled());
    text.enable(Default::default()).unwrap();
    assert!(text.enabled());
    let hits = text
        .search(&TextSearch {
            query: "fox".into(),
            ..Default::default()
        })
        .unwrap();
    assert!(!hits.limited);
    assert_eq!(hits.hits.len(), 1);
    let h = &hits.hits[0];
    assert_eq!(h.subject.as_ref().unwrap().to_string(), "<http://ex.org/a>");
    assert_eq!(h.literal.as_ref().unwrap().value(), "red <fox> jumps");
    let snippet = h.snippet.as_deref().unwrap();
    assert!(
        snippet.contains("<mark>") && snippet.contains("&lt;"),
        "{snippet}"
    );
    let j = serde_json::to_value(&hits).unwrap();
    assert_eq!(j["hits"][0]["s"]["value"], "http://ex.org/a");
    let plain = text
        .search(&TextSearch {
            query: "whale".into(),
            highlight: false,
            limit: 1,
            ..Default::default()
        })
        .unwrap();
    assert!(plain.limited && plain.hits[0].snippet.is_none());
}

/// `TextIndex::hits` reads the snapshot it is given, and a search without highlighting returns a
/// literal as stored, with the private-use characters that would mark a match.
#[cfg(feature = "text")]
#[test]
fn text_hits_read_a_snapshot_and_keep_unmarked_literals() {
    use sparkles::handles::TextSearch;
    let ds = Dataset::memory();
    ds.load_str(
        "<http://ex.org/a> <http://www.w3.org/2000/01/rdf-schema#label> \"red \u{e000}fox\" .",
        RdfFormat::Turtle,
    )
    .unwrap();
    let text = ds.indexes().text();
    text.enable(Default::default()).unwrap();
    let search = TextSearch {
        query: "fox".into(),
        highlight: false,
        ..Default::default()
    };
    let snap = ds.snapshot();
    let hits = text.hits(snap.clone(), &search).unwrap();
    assert_eq!(hits.commit, snap.commit);
    assert_eq!(hits.hits.len(), 1);
    assert_eq!(
        hits.hits[0].literal.as_ref().unwrap().value(),
        "red \u{e000}fox"
    );
    assert_eq!(text.search(&search).unwrap().hits.len(), 1);
    let call = sparkles::handles::text_call(
        "?s ?score",
        &[oxrdf::NamedNode::new_unchecked("urn:p")],
        "a \"quoted\" query",
        5,
        Some("en"),
        false,
    );
    assert_eq!(
        call,
        r#"(?s ?score) <http://jena.apache.org/text#query> (<urn:p> "a \"quoted\" query" 5 "lang:en")"#
    );
}

#[test]
fn schema_reports_are_kept_paged_and_compared() {
    use sparkles::handles::{Computed, ReportRequest};
    let (_dir, ds) = persistent();
    ds.update(
        "INSERT DATA { <http://ex.org/a> a <http://ex.org/A> . <http://ex.org/b> a <http://ex.org/B> . <http://ex.org/c> a <http://ex.org/C> }",
    )
    .unwrap();
    let schema = ds.schema();
    let first = schema
        .report(&ReportRequest {
            limit: 2,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(first.computed, Computed::Full);
    let page = first.classes();
    assert_eq!((page.items.len(), page.total), (2, 3));
    let next = page.next.clone().unwrap();
    assert_eq!(
        serde_json::to_value(first.summary("ds")).unwrap()["dataset"],
        "ds"
    );
    // the next page reads the kept report
    let second = schema
        .report(&ReportRequest {
            limit: 2,
            cursor: Some(next.clone()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(second.computed, Computed::Cached);
    let rest = second.classes();
    assert_eq!(rest.items.len(), 1);
    assert!(rest.next.is_none());
    // a cursor of another selection, and a malformed one, are refused
    let other = ReportRequest {
        cursor: Some(next.clone()),
        options: sparkles::schema::SchemaOptions {
            subject_classes: true,
            ..Default::default()
        },
        ..Default::default()
    };
    assert!(matches!(
        schema.report(&other),
        Err(sparkles::Error::Invalid(_))
    ));
    let bad = ReportRequest {
        cursor: Some("nonsense".into()),
        ..Default::default()
    };
    assert!(matches!(
        schema.report(&bad),
        Err(sparkles::Error::Invalid(_))
    ));
    // after a write, a report brought up to date from the changes
    ds.update("INSERT DATA { <http://ex.org/d> a <http://ex.org/D> }")
        .unwrap();
    let later = schema.report(&ReportRequest::default()).unwrap();
    assert!(
        matches!(later.computed, Computed::Updated(_)),
        "{:?}",
        later.computed
    );
    assert_eq!(later.report.classes.len(), 4);
    // the old cursor's report is no longer kept, so the report of its commit is computed
    // again: the page continues where the first one ended, in the state it was read in
    let stale = ReportRequest {
        limit: 2,
        cursor: Some(next.clone()),
        ..Default::default()
    };
    let old = schema.report(&stale).unwrap();
    assert_eq!(old.computed, Computed::Full);
    assert_eq!((old.classes().items.len(), old.classes().total), (1, 3));
    // a cursor of a commit that cannot be read is stale
    let mut doc: serde_json::Value = serde_json::from_slice(
        &base64::Engine::decode(&base64::engine::general_purpose::URL_SAFE_NO_PAD, &next).unwrap(),
    )
    .unwrap();
    doc["c"] = 99_999.into();
    let future = ReportRequest {
        limit: 2,
        cursor: Some(base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            serde_json::to_vec(&doc).unwrap(),
        )),
        ..Default::default()
    };
    assert!(matches!(
        schema.report(&future),
        Err(sparkles::Error::Conflict(_))
    ));
    // so is a cursor of another dataset
    doc["d"] = "00000000-0000-0000-0000-000000000000".into();
    doc["c"] = 1.into();
    let foreign = ReportRequest {
        limit: 2,
        cursor: Some(base64::Engine::encode(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD,
            serde_json::to_vec(&doc).unwrap(),
        )),
        ..Default::default()
    };
    assert!(matches!(
        schema.report(&foreign),
        Err(sparkles::Error::Conflict(_))
    ));
    let (diff, _) = schema
        .diff(
            &At::Commit(ds.head_commit().seq - 1),
            &ReportRequest::default(),
        )
        .unwrap();
    assert_eq!(diff.classes.added.len(), 1);
    // a missing graph keeps the schema error as the source
    let missing = ReportRequest {
        options: sparkles::schema::SchemaOptions {
            graph: sparkles::schema::GraphSelection::parse("http://ex.org/none").unwrap(),
            ..Default::default()
        },
        ..Default::default()
    };
    let e = schema.report(&missing).unwrap_err();
    assert_eq!(e.code(), "no-such-graph");
    assert!(sparkles::handles::schema_error_of(&e).is_some());
    let layer = schema.constraints(&Default::default()).unwrap();
    assert!(layer.is_empty());
}

/// A cursor names the dataset and the commit of its report, so it continues after the
/// process restarts and after a compaction.
#[test]
fn schema_cursors_survive_a_restart_and_a_compaction() {
    use sparkles::handles::ReportRequest;
    let (dir, ds) = persistent();
    ds.update(
        "INSERT DATA { <http://ex.org/a> a <http://ex.org/A> . <http://ex.org/b> a <http://ex.org/B> . <http://ex.org/c> a <http://ex.org/C> }",
    )
    .unwrap();
    let first = ds
        .schema()
        .report(&ReportRequest {
            limit: 2,
            ..Default::default()
        })
        .unwrap();
    let next = first.classes().next.clone().unwrap();
    let head = first.snapshot.commit;
    drop(first);
    drop(ds);

    let ds = Dataset::open(dir.path().join("db")).unwrap();
    let at = |cursor: &str| ReportRequest {
        limit: 2,
        cursor: Some(cursor.to_string()),
        ..Default::default()
    };
    let r = ds.schema().report(&at(&next)).unwrap();
    assert_eq!(r.classes().items.len(), 1);
    assert_eq!(r.report.snapshot.commit, head);
    // a compaction keeps the commit
    ds.compact_with(&Default::default(), &sparkles::task::Control::none())
        .unwrap();
    let r = ds.schema().report(&at(&next)).unwrap();
    assert_eq!((r.classes().items.len(), r.classes().total), (1, 3));
    // and a write after the restart leaves the old state readable
    ds.update("INSERT DATA { <http://ex.org/d> a <http://ex.org/D> }")
        .unwrap();
    let r = ds.schema().report(&at(&next)).unwrap();
    assert_eq!((r.classes().items.len(), r.classes().total), (1, 3));
    assert_eq!(r.report.snapshot.commit, head);
}

#[test]
fn describe_and_compaction_report_their_status() {
    let (_dir, ds) = persistent();
    let describe = ds.settings().describe();
    let j = serde_json::to_value(describe.status()).unwrap();
    assert_eq!(j["mode"], "cbd");
    assert_eq!(j["source"], "default");
    assert!(j["maxTriples"].is_null());
    assert_eq!(j["modes"], serde_json::json!(["cbd", "scbd", "outgoing"]));
    let mut o = describe.get();
    o.max_triples = Some(10);
    describe.set(o).unwrap();
    let j = serde_json::to_value(describe.status()).unwrap();
    assert_eq!(j["maxTriples"], 10);
    assert_eq!(j["source"], "dataset");

    let compaction = ds.settings().compaction();
    let base = sparkles::store::CompactionPolicy::default();
    let s = compaction.status(&base);
    assert!(s.enabled);
    assert_eq!(s.policy, compaction.effective(&base));
    let j = serde_json::to_value(&s).unwrap();
    assert_eq!(j["state"], "idle");
    assert!(j.get("trigger").is_none(), "{j}");
    ds.update("INSERT DATA { <http://ex.org/c> <http://ex.org/p> 3 }")
        .unwrap();
    let mut own = compaction.get();
    own.set("maxDeltaQuads", "1").unwrap();
    compaction.set(own).unwrap();
    let s = compaction.status(&base);
    assert_eq!(
        s.trigger.as_ref().map(|t| t.kind),
        Some(sparkles::store::TriggerKind::MaxDelta)
    );
    let j = serde_json::to_value(&s).unwrap();
    assert_eq!(j["state"], "due");
    assert!(
        j["trigger"].as_str().unwrap().contains("maxDeltaQuads"),
        "{j}"
    );
    let mut own = compaction.get();
    own.set("enabled", "false").unwrap();
    compaction.set(own).unwrap();
    assert_eq!(
        compaction.status(&base).state,
        sparkles::handles::CompactionState::Off
    );
}

#[test]
fn stored_queries_run_an_older_version_and_name_a_broken_file() {
    let (dir, ds) = persistent();
    let def = |q: &str| -> sparkles::stored::Definition {
        serde_json::from_value(serde_json::json!({ "query": q })).unwrap()
    };
    let q = ds.queries();
    assert!(q.error().is_none());
    q.put(
        "v",
        def("SELECT ?v WHERE { ?s <http://ex.org/p> ?v }"),
        Default::default(),
    )
    .unwrap();
    q.put(
        "v",
        def("SELECT ?v WHERE { <http://ex.org/a> <http://ex.org/p> ?v }"),
        Default::default(),
    )
    .unwrap();
    let none = BTreeMap::new();
    let rows = |version| {
        q.run_version("v", version, &none, &Default::default())
            .map(|r| r.table().len())
    };
    assert_eq!(rows(Some(1)).unwrap(), 2);
    assert_eq!(rows(None).unwrap(), 1);
    assert_eq!(rows(Some(9)).unwrap_err().code(), "not-found");
    drop((q, ds));

    let db = dir.path().join("db");
    std::fs::write(db.join("queries.json"), "{ not json").unwrap();
    let ds = Dataset::open(&db).unwrap();
    assert!(ds.queries().error().unwrap().contains("queries.json"));
    assert!(ds.queries().list().is_empty());
}

#[cfg(feature = "reasoning")]
#[test]
fn reasoning_runs_records_and_reports_freshness() {
    use sparkles::reasoning::ReasonRequest;
    let (_dir, ds) = persistent();
    ds.update(
        "INSERT DATA { <http://ex.org/C> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <http://ex.org/B> . <http://ex.org/x> a <http://ex.org/C> }",
    )
    .unwrap();
    let ask = "ASK { <http://ex.org/x> a <http://ex.org/B> }";
    assert!(ds.reasoning().status().is_none());
    assert!(!ds.ask(ask).unwrap());
    let reports = Arc::new(Mutex::new(Vec::new()));
    let r2 = reports.clone();
    let ctl = Control {
        progress: Progress::new(move |f, m: &str| r2.lock().unwrap().push((f, m.to_string()))),
        ..Control::none()
    };
    let out = ds
        .reasoning()
        .run_with(&ReasonRequest::default(), &ctl)
        .unwrap();
    assert!(out.report.inferred > 0);
    assert_eq!(out.record.profile, "rdfs");
    assert_eq!(reports.lock().unwrap().last().unwrap().0, 1.0);
    // the inferences are part of the default graph, and fresh
    assert!(ds.ask(ask).unwrap());
    let s = ds.reasoning().status().unwrap();
    assert_eq!(s.freshness.stale, Some(false));
    // a change to the default graph makes them stale; a rerun updates them
    ds.update("INSERT DATA { <http://ex.org/y> a <http://ex.org/C> }")
        .unwrap();
    assert_eq!(ds.reasoning().status().unwrap().freshness.stale, Some(true));
    let again = ds
        .reasoning()
        .run(&ds.reasoning().record().unwrap().rerun().unwrap())
        .unwrap();
    assert_eq!(again.record.run.unwrap().method, "incremental");
    assert_eq!(
        ds.reasoning().status().unwrap().freshness.stale,
        Some(false)
    );
    let d = ds
        .reasoning()
        .diagnostics(&sparkles_reasoner_options())
        .unwrap();
    assert_eq!(d.commit, ds.head_commit().seq);
    // cancelled before it starts, nothing changes
    let cancel = Cancel::new();
    cancel.cancel();
    let stopped = ds.reasoning().run_with(
        &ReasonRequest::default(),
        &Control {
            cancel,
            ..Control::none()
        },
    );
    assert!(matches!(stopped, Err(sparkles::Error::Cancelled)));
    assert!(ds.reasoning().clear().unwrap() > 0);
    assert!(ds.reasoning().status().is_none());
}

/// A run past `ReasonRequest::max_inferred` fails with the `inferred-limit` code and
/// commits nothing. `Some(usize::MAX)` sets no limit.
#[cfg(feature = "reasoning")]
#[test]
fn reasoning_stops_at_the_requested_limit_of_inferred_triples() {
    use sparkles::reasoning::ReasonRequest;
    use sparkles::reasoning::reasoner::Profile;
    let (_dir, ds) = persistent();
    ds.update(
        "PREFIX ex: <http://ex.org/> PREFIX owl: <http://www.w3.org/2002/07/owl#>
         INSERT DATA { ex:p a owl:TransitiveProperty .
           ex:a0 ex:p ex:a1 . ex:a1 ex:p ex:a2 . ex:a2 ex:p ex:a3 . ex:a3 ex:p ex:a4 }",
    )
    .unwrap();
    let head = ds.head_commit().seq;
    let run = |max_inferred| {
        ds.reasoning().run(&ReasonRequest {
            profile: Profile::OwlRl,
            max_inferred,
            ..ReasonRequest::default()
        })
    };
    match run(Some(3)) {
        Err(sparkles::Error::Component(c)) => {
            assert_eq!(c.component, "reasoner");
            assert_eq!(c.code, sparkles::reasoning::run::INFERRED_LIMIT);
            assert!(
                c.message.contains("limit of 3 inferred triples"),
                "{}",
                c.message
            );
        }
        other => panic!("expected the limit error, got {other:?}"),
    }
    assert_eq!(ds.head_commit().seq, head);
    assert!(ds.reasoning().status().is_none());
    assert!(run(Some(usize::MAX)).unwrap().report.inferred >= 6);
    assert!(run(None).unwrap().report.inferred >= 6);
}

/// F16 §8: the literal typings of the generalized facts join the diagnostics only for the
/// profiles whose rules OWL 2 entails. A Jena rule can type a literal with any datatype,
/// so the same typing from a rules profile is not reported.
#[cfg(feature = "reasoning")]
#[test]
fn literal_typings_come_only_from_sound_profiles() {
    use sparkles::reasoning::ReasonRequest;
    use sparkles::reasoning::reasoner::Profile;
    let (_dir, ds) = persistent();
    ds.update(
        "PREFIX ex: <http://ex.org/> PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         INSERT DATA { ex:D rdfs:subClassOf <http://www.w3.org/2001/XMLSchema#integer> .
                       ex:p rdfs:range ex:D . ex:a ex:p \"abc\" }",
    )
    .unwrap();
    let typed = |profile: Profile| {
        ds.reasoning()
            .run(&ReasonRequest {
                profile,
                ..ReasonRequest::default()
            })
            .unwrap();
        let d = ds
            .reasoning()
            .diagnostics(
                &sparkles::reasoning::reasoner::diagnostics::DiagnoseOptions {
                    checks: vec!["literal-not-in-datatype".into()],
                    ..sparkles_reasoner_options()
                },
            )
            .unwrap();
        d.report
            .findings
            .iter()
            .filter(|f| f.focus.to_string() == "\"abc\"")
            .count()
    };
    assert_eq!(typed(Profile::Rdfs), 1);
    let rule = "[t: (?x <http://ex.org/p> ?v) -> \
                (?v <http://www.w3.org/1999/02/22-rdf-syntax-ns#type> \
                 <http://www.w3.org/2001/XMLSchema#integer>)]";
    assert_eq!(typed(Profile::Rules(rule.into())), 0);
    assert_eq!(typed(Profile::Rdfs), 1);
}

#[cfg(feature = "reasoning")]
fn sparkles_reasoner_options() -> sparkles::reasoning::reasoner::diagnostics::DiagnoseOptions {
    sparkles::reasoning::reasoner::diagnostics::DiagnoseOptions {
        checks: Vec::new(),
        limit: 10,
        inferences: true,
        graphs: Vec::new(),
        closure: sparkles::reasoning::reasoner::diagnostics::Closure::Subclass,
        timeout: None,
        prefixes: Vec::new(),
        grant: None,
    }
}

#[cfg(feature = "cypher")]
#[test]
fn cypher_settings_and_queries() {
    use sparkles::handles::cypher::{CypherError, Options, Settings};
    use sparkles::history::At;
    let (dir, ds) = persistent();
    ds.update(
        "INSERT DATA { <http://ex.org/a> a <http://ex.org/Person> ; <http://ex.org/name> \"Ann\" }",
    )
    .unwrap();
    let commit = ds.head_commit().seq;
    let cypher = ds.cypher();
    assert_eq!(*cypher.settings(), Settings::default());
    let settings = Settings {
        namespace: Some("http://ex.org/".into()),
        ..Default::default()
    };
    cypher.set_settings(settings.clone()).unwrap();
    assert_eq!(*ds.cypher().settings(), settings);
    assert!(walk(dir.path()).iter().any(|p| p.ends_with("cypher.json")));
    assert_eq!(ds.head_commit().seq, commit);

    let parameters = serde_json::json!({ "name": "Ann" });
    let parameters = parameters.as_object().unwrap();
    let q = "MATCH (p:Person {name: $name}) RETURN p.name AS name";
    let answer = cypher.query(q, parameters, &Options::default()).unwrap();
    assert_eq!(answer.fields(), ["name"]);
    assert_eq!(answer.len(), 1);

    ds.update("DELETE WHERE { <http://ex.org/a> ?p ?o }")
        .unwrap();
    assert_eq!(
        cypher
            .query(q, parameters, &Options::default())
            .unwrap()
            .len(),
        0
    );
    let past = cypher
        .prepare(
            q,
            parameters,
            Some(&At::Commit(commit)),
            &Options::default(),
        )
        .unwrap()
        .run(false)
        .unwrap();
    assert_eq!(past.len(), 1);
    let refused = cypher.query(
        "MATCH (n) DELETE n",
        &Default::default(),
        &Options::default(),
    );
    assert!(
        matches!(refused, Err(CypherError::Query(d)) if d.code.as_str() == "cypher-unsupported")
    );
}

/// A past state is read on the memory and within the deadline of its request.
#[cfg(feature = "cypher")]
#[test]
fn a_past_cypher_state_spends_the_request_limits() {
    use sparkles::access::Preparation;
    use sparkles::handles::cypher::{CypherError, Options};
    use sparkles::sparql::QueryOptions;
    use sparkles::{BudgetKind, Error};
    let (dir, ds) = persistent();
    let mut bulk = String::new();
    for i in 0..60_000 {
        bulk += &format!("<http://ex.org/b{i}> <http://ex.org/bulk> {i} .\n");
    }
    ds.load_str(&bulk, RdfFormat::Turtle).unwrap();
    let at = At::Commit(ds.head_commit().seq);
    ds.update("DELETE WHERE { ?s <http://ex.org/bulk> ?o }")
        .unwrap();
    drop(ds);
    // each read opens the dataset anew, so that no cache holds the past state
    let open = || Dataset::open(dir.path().join("db")).unwrap();
    let replay = {
        let ds = open();
        let preparation = Preparation::for_request(&QueryOptions::default()).unwrap();
        let _past = ds
            .store()
            .snapshot_at_controlled(&at, &preparation)
            .unwrap();
        preparation.used()
    };
    assert!(replay > 1 << 20, "{replay}");

    let ds = open();
    let ask = |at: Option<&At>, query: QueryOptions| {
        let options = Options {
            query,
            ..Default::default()
        };
        ds.cypher()
            .prepare(
                "MATCH (n) RETURN count(n)",
                &Default::default(),
                at,
                &options,
            )
            .and_then(|p| p.run(true))
    };
    let half = QueryOptions {
        max_memory_bytes: Some(replay / 2),
        ..Default::default()
    };
    ask(None, half.clone()).unwrap();
    assert!(matches!(
        ask(Some(&at), half),
        Err(CypherError::Engine(Error::BudgetExceeded(b))) if b.kind == BudgetKind::Memory
    ));
    let late = QueryOptions {
        timeout: Some(Duration::from_secs(3600)),
        deadline: Some(std::time::Instant::now()),
        ..Default::default()
    };
    assert!(matches!(
        ask(Some(&at), late),
        Err(CypherError::Engine(Error::Timeout))
    ));
    ask(Some(&at), QueryOptions::default()).unwrap();
}

/// Every file below `dir`.
#[cfg(feature = "cypher")]
fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

#[cfg(feature = "graphql")]
#[test]
fn graphql_drafts_installs_and_runs() {
    let (_dir, ds) = persistent();
    ds.update(
        "INSERT DATA { <http://ex.org/a> a <http://ex.org/Person> ; <http://ex.org/name> \"Ann\" }",
    )
    .unwrap();
    let gql = ds.graphql();
    assert!(gql.sdl().unwrap().is_none());
    let none = gql.execute(
        &sparkles_graphql_request("{ __typename }"),
        &Default::default(),
    );
    assert!(matches!(none, Err(sparkles::Error::NotFound(_))));
    let (draft, commit) = gql.draft("ds", Default::default()).unwrap();
    assert_eq!(commit, ds.head_commit().seq);
    assert!(draft.sdl.contains("Person"), "{}", draft.sdl);
    let (saved, _) = gql
        .put(
            sparkles::handles::graphql::Config::new(draft.sdl.clone()),
            Default::default(),
        )
        .unwrap();
    assert!(saved.created);
    assert!(gql.sdl().unwrap().unwrap().contains("Person"));
    let r = gql
        .execute(
            &sparkles_graphql_request("{ __typename }"),
            &Default::default(),
        )
        .unwrap();
    assert!(r.body.is_object(), "{}", r.body);
    // a schema that does not compile keeps its errors as the source
    let Err(e) = gql.put(
        sparkles::handles::graphql::Config::new("type X { y: Nope }".to_string()),
        Default::default(),
    ) else {
        panic!("an invalid mapping schema was installed");
    };
    assert_eq!(e.code(), "invalid-schema");
    assert!(gql.reset(None).unwrap());
}

#[test]
fn clearing_the_union_graph_is_refused() {
    let (_dir, ds) = persistent();
    for g in ["http://ex.org/g1", "http://ex.org/g2"] {
        ds.load_str_into(DATA, RdfFormat::Turtle, g).unwrap();
    }
    let e = ds.union_graph().clear().unwrap_err();
    assert!(e.to_string().contains("read-only"), "{e}");
    assert_eq!(ds.len(), 6);
    assert_eq!(
        ds.named_graph("http://ex.org/g1").unwrap().clear().unwrap(),
        2
    );
    assert_eq!(ds.default_graph().clear().unwrap(), 2);
    assert_eq!(ds.len(), 2);
}

/// A draft shows the write guard's shapes only to a caller that may read every shapes
/// graph of the guard, as the schema report does.
#[cfg(all(feature = "graphql", feature = "shacl"))]
#[test]
fn a_graphql_draft_hides_guard_shapes_the_caller_cannot_read() {
    use sparkles::access::{GraphAccess, GraphRule, Graphs};
    use sparkles::handles::graphql::DraftRequest;
    let (_dir, ds) = persistent();
    ds.load_str_into(
        "@prefix sh: <http://www.w3.org/ns/shacl#> . @prefix ex: <http://ex.org/> .
         ex:S a sh:NodeShape ; sh:targetClass ex:Hidden ; sh:property [ sh:path ex:salary ] .",
        RdfFormat::Turtle,
        "http://ex.org/shapes",
    )
    .unwrap();
    let cfg = serde_json::json!({
        "mode": "warn", "shapes": { "graphs": ["http://ex.org/shapes"] }
    });
    ds.validation()
        .guard()
        .set_shacl(serde_json::from_value(cfg).unwrap())
        .unwrap();
    let draft = |graphs: Option<&[&str]>, source: Option<&str>| {
        ds.graphql()
            .draft(
                "ds",
                DraftRequest {
                    source: source.map(str::to_string),
                    view: graphs.map(|g| {
                        let read = Graphs::Only(GraphRule::new(g, &[]));
                        Arc::new(GraphAccess::graphs(read, Graphs::none()))
                    }),
                    ..Default::default()
                },
            )
            .map(|(d, _)| d.sdl)
    };
    let shown = draft(None, Some("shapes")).unwrap();
    assert!(shown.contains("Hidden"), "{shown}");
    let shown = draft(Some(&["http://ex.org/shapes"]), Some("shapes")).unwrap();
    assert!(shown.contains("Hidden"), "{shown}");
    // refused as for a dataset without a guard
    let refused = draft(Some(&["default"]), Some("shapes"));
    assert!(
        matches!(&refused, Err(e) if e.to_string().contains("no SHACL write-time validation")),
        "{refused:?}"
    );
    // and the default source falls back to the data
    let observed = draft(Some(&["default"]), None).unwrap();
    assert!(!observed.contains("Hidden"), "{observed}");
    assert!(observed.contains("drafted from the data"), "{observed}");
}

#[test]
fn first_load_distinct_counts_survive_reopen_and_compaction() {
    let (dir, ds) = persistent();
    drop(ds);
    let ds = Dataset::open(dir.path().join("db")).unwrap();
    for base in [0, 2] {
        if base > 0 {
            ds.compact().unwrap();
        }
        let stats = ds.stats(&Default::default()).unwrap();
        assert_eq!(stats.base_quads, base);
        let p = &stats.predicates[0];
        assert_eq!(
            (p.count, p.distinct_subjects, p.distinct_objects),
            (2, 2, 2)
        );
    }
}

#[test]
fn stats_count_graphs_predicates_and_classes() {
    let (_dir, ds) = persistent();
    ds.update(
        "INSERT DATA { <http://ex.org/a> a <http://ex.org/A> . GRAPH <http://ex.org/g> { <http://ex.org/b> a <http://ex.org/A> } }",
    )
    .unwrap();
    let s = ds.stats(&Default::default()).unwrap();
    assert_eq!(s.commit, ds.head_commit().seq);
    assert_eq!(s.quads, 4);
    assert_eq!(s.graphs.len(), 2);
    assert_eq!(s.classes[0].iri, "http://ex.org/A");
    assert_eq!(s.classes[0].instances, 2);
    assert!(s.at.is_none());
    let past = ds
        .stats(&sparkles::stats::StatsOptions {
            at: Some(At::Commit(ds.head_commit().seq - 1)),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(past.quads, 2);
    assert!(past.at.is_some());
    let j = serde_json::to_value(&s).unwrap();
    assert_eq!(j["baseQuads"].as_u64(), Some(s.base_quads));
    assert!(j["resultCache"]["enabled"].is_boolean());
}

#[cfg(feature = "graphql")]
#[test]
fn stored_graphql_queries_hold_their_schema() {
    use sparkles::handles::graphql::Config;
    let (_dir, ds) = persistent();
    ds.update(
        "INSERT DATA { <http://ex.org/a> a <http://ex.org/P> ; <http://ex.org/name> \"Ann\" }",
    )
    .unwrap();
    let def = |q: &str| -> sparkles::stored::Definition {
        serde_json::from_value(serde_json::json!({ "language": "graphql", "query": q })).unwrap()
    };
    let doc = "query($n: String!) { allP(filter: { name: { eq: $n } }) { totalCount } }";
    let put = |q: &str| ds.queries().put("people", def(q), Default::default());
    assert!(matches!(put(doc), Err(sparkles::Error::Conflict(_))));
    let sdl = "extend schema @rdf(vocab: \"http://ex.org/\")\ntype P { name: String age: Int }";
    let gql = ds.graphql();
    gql.put(Config::new(sdl), Default::default()).unwrap();
    assert!(put("{ nope }").is_err());
    put(doc).unwrap();
    let run = |n: &str| {
        let variables = serde_json::json!({ "n": n }).as_object().unwrap().clone();
        gql.run_stored("people", None, variables, &Default::default())
            .unwrap()
            .body
    };
    assert_eq!(run("Ann")["data"]["allP"]["totalCount"], 1);
    assert_eq!(run("Bob")["data"]["allP"]["totalCount"], 0);
    let less = sdl.replace("name: String ", "");
    let broken = gql.put(Config::new(less.clone()), Default::default());
    assert!(
        matches!(&broken, Err(sparkles::Error::Conflict(m)) if m.contains("people")),
        "{:?}",
        broken.err()
    );
    assert!(gql.reset(None).is_err());
    gql.put_with(Config::new(less), Default::default(), true)
        .unwrap();
    assert_eq!(
        run("Ann")["errors"][0]["extensions"]["code"],
        "STORED_QUERY_INVALID"
    );
    assert!(gql.reset(None).unwrap());
}

#[cfg(feature = "graphql")]
fn sparkles_graphql_request(q: &str) -> sparkles::handles::graphql::Request {
    sparkles::handles::graphql::Request {
        query: q.into(),
        operation_name: None,
        variables: Default::default(),
    }
}

#[test]
fn algorithms_and_named_projections() {
    use sparkles::algo::catalog::{PredicateDef, ProjectionDef};
    use sparkles::sparql::QueryOptions;
    use sparkles::sparql::algorun::{AlgoRequest, ProjectionRef};
    const ALGO: &str = "urn:x-sparkles:algo#";
    let (dir, ds) = persistent();
    ds.update(
        "INSERT DATA { <http://ex.org/b> <http://ex.org/p> <http://ex.org/a> . \
         <http://ex.org/a> <http://ex.org/p> <http://ex.org/b> }",
    )
    .unwrap();
    let def = ProjectionDef {
        predicates: Some(vec![PredicateDef::new("http://ex.org/p", None)]),
        ..Default::default()
    };
    let (st, created) = ds
        .algorithms()
        .projections()
        .put("p", def.clone(), None, None)
        .unwrap();
    assert!(created && st.revision == 1);
    // the definition survives a reopen
    drop(ds);
    let ds = Dataset::open(dir.path().join("db")).unwrap();
    assert_eq!(
        ds.algorithms().projections().get("p").unwrap().definition,
        def
    );
    // a SPARQL query and an update find it
    let wcc = format!(
        "SERVICE <{ALGO}wcc> {{ [] <{ALGO}projection> \"p\" ; <{ALGO}node> ?n ; <{ALGO}component> ?c }}"
    );
    let r = ds
        .query(&format!("SELECT ?n ?c WHERE {{ {wcc} }}"))
        .unwrap();
    assert_eq!(r.len(), 2);
    ds.update(&format!(
        "INSERT {{ <urn:out> <urn:n> ?n }} WHERE {{ {wcc} }}"
    ))
    .unwrap();
    // a request
    let req = AlgoRequest {
        algorithm: "pageRank".into(),
        projection: Some(ProjectionRef::Named("p".into())),
        params: Default::default(),
        write: None,
    };
    let r = ds.algorithms().run(&req, &QueryOptions::default()).unwrap();
    assert_eq!(r.len(), 2);
    let stats = ds
        .algorithms()
        .stats(&req, &QueryOptions::default())
        .unwrap();
    assert!(stats.as_str().contains("\"nodes\":2"), "{stats}");
    assert!(ds.algorithms().projections().delete("p", None).unwrap());
    assert!(ds.algorithms().projections().list().is_empty());
}

#[test]
fn a_projection_is_exported_as_arrow_streams() {
    use sparkles::sparql::QueryOptions;
    use sparkles::sparql::algoexport::{ExportRequest, ExportTable};
    let (_dir, ds) = persistent();
    ds.update("INSERT DATA { <urn:a> <urn:p> <urn:b> . <urn:b> <urn:p> <urn:c> }")
        .unwrap();
    let def = sparkles::algo::catalog::ProjectionDef::from_json(
        serde_json::json!({"predicates": ["urn:p"]}),
    )
    .unwrap();
    ds.algorithms()
        .projections()
        .put("links", def, None, None)
        .unwrap();
    // the dataset's own projections are found without options that name them
    let req = ExportRequest::from_json(serde_json::json!({"projection": "links"})).unwrap();
    let opts = QueryOptions::default();
    let export = ds.algorithms().export(&req, &opts).unwrap();
    let before = ds.head_commit().seq;
    let past = ds.snapshot();
    ds.update("INSERT DATA { <urn:c> <urn:p> <urn:d> }")
        .unwrap();
    assert_eq!(export.info().commit, before);
    assert_eq!((export.info().nodes, export.info().edges), (3, 2));
    let bytes = |export: &sparkles::sparql::algoexport::ProjectionExport| {
        let mut out = Vec::new();
        for table in ExportTable::ALL {
            export.write_ipc(table, &mut out).unwrap();
        }
        // each export has a UUID of its own, which both tables name
        let id = export.info().export.as_bytes();
        let ids: Vec<usize> = (0..out.len())
            .filter(|&at| out[at..].starts_with(id))
            .collect();
        assert_eq!(ids.len(), 2);
        for at in ids {
            out[at..at + id.len()].fill(b'-');
        }
        out
    };
    let head = ds.algorithms().export(&req, &opts).unwrap();
    assert_eq!((head.info().nodes, head.info().edges), (4, 3));
    // a snapshot gives the same bytes again
    let again = ds
        .algorithms()
        .export_of(past, &req, &ds.with_query_defaults(&opts))
        .unwrap();
    assert_eq!(bytes(&again), bytes(&export));
    assert_ne!(bytes(&head), bytes(&export));
}

#[test]
fn algorithms_graphalytics_clustering_request() {
    use sparkles::sparql::{QueryOptions, algorun::AlgoRequest};
    let (_dir, ds) = persistent();
    ds.update("INSERT DATA { <urn:a> <urn:p> <urn:b>, <urn:c> . <urn:b> <urn:p> <urn:c> }")
        .unwrap();
    let req = AlgoRequest::from_json(serde_json::json!({"algorithm":"clustering","projection":{"predicates":["urn:p"]},"params":{"graphalytics":true}})).unwrap();
    let result = ds.algorithms().run(&req, &QueryOptions::default()).unwrap();
    assert_eq!(result.variables(), ["node", "coefficient"]);
    assert_eq!(result.len(), 3);
    for row in result.rows().unwrap() {
        assert!(
            matches!(&row.values()[1], Some(oxrdf::Term::Literal(l)) if l.value().parse::<f64>().unwrap() == 0.5)
        );
    }
    let stats = ds
        .algorithms()
        .stats(&req, &QueryOptions::default())
        .unwrap();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(stats.as_str()).unwrap()["nodes"],
        3
    );
}

fn algorithms_empty_stats(populated: bool) {
    use sparkles::sparql::{QueryOptions, algorun::AlgoRequest};
    let ds = Dataset::memory();
    if populated {
        ds.update("INSERT DATA { <urn:a> <urn:p> <urn:b> }")
            .unwrap();
    }
    let req = AlgoRequest::from_json(
        serde_json::json!({"algorithm":"pageRank","projection":{"predicates":["urn:absent"]}}),
    )
    .unwrap();
    let text = ds
        .algorithms()
        .stats(&req, &QueryOptions::default())
        .unwrap();
    let j: serde_json::Value = serde_json::from_str(text.as_str()).unwrap();
    assert_eq!(j["nodes"], 0);
    assert_eq!(j["edges"], 0);
    assert_eq!(j["iterations"], 0);
    assert_eq!(j["converged"], true);
    assert!(
        ds.algorithms()
            .run(&req, &QueryOptions::default())
            .unwrap()
            .is_empty()
    );
}

#[test]
fn algorithms_stats_on_empty_dataset() {
    algorithms_empty_stats(false);
}

#[test]
fn algorithms_stats_with_absent_predicate() {
    algorithms_empty_stats(true);
}

#[test]
fn algorithms_numerical_refusal_has_no_rows_stats_or_writeback() {
    use sparkles::algo::catalog::{PredicateDef, ProjectionDef};
    use sparkles::sparql::{
        QueryOptions,
        algorun::{AlgoRequest, ProjectionRef, WriteMode, WriteSpec},
    };
    let (_dir, ds) = persistent();
    ds.load_str(
        "<http://ex/a> <http://ex/edge> <http://ex/c> {| <http://ex/w> 1e0 |} .
         <http://ex/a> <http://ex/edge> <http://ex/b> {| <http://ex/w> 1e0 |} .
         <http://ex/c> <http://ex/edge> <http://ex/b> {| <http://ex/w> 1.401298464324817e-45 |} .
         <http://ex/b> <http://ex/edge> <http://ex/d> {| <http://ex/w> 1e0 |} .",
        RdfFormat::Turtle,
    )
    .unwrap();
    let before = ds.head_commit().seq;
    let mut req = AlgoRequest {
        algorithm: "betweenness".into(),
        projection: Some(ProjectionRef::Inline(ProjectionDef {
            predicates: Some(vec![PredicateDef::new("http://ex/edge", None)]),
            weight: Some("http://ex/w".into()),
            direction: Some("forward".into()),
            ..Default::default()
        })),
        params: [("samples".into(), 8.into())].into_iter().collect(),
        write: None,
    };
    let rows = ds.algorithms().run(&req, &QueryOptions::default());
    assert!(
        matches!(&rows,Err(sparkles::Error::Invalid(m)) if m.contains("shortest-path distance cannot increase at floating-point precision")),
        "{:?}",
        rows.err()
    );
    let stats = ds.algorithms().stats(&req, &QueryOptions::default());
    assert!(
        matches!(&stats,Err(sparkles::Error::Invalid(m)) if m.contains("shortest-path distance cannot increase at floating-point precision")),
        "{stats:?}"
    );
    req.write = Some(WriteSpec {
        graph: "urn:precision:out".into(),
        mode: WriteMode::Replace,
        predicates: [("score".into(), "http://ex/score".into())].into(),
        batch_size: Some(1),
        atomic: false,
    });
    let result = ds
        .algorithms()
        .run_write(&req, &QueryOptions::default(), None, &Control::none());
    assert!(
        matches!(&result,Err(sparkles::Error::Invalid(m)) if m.contains("shortest-path distance cannot increase at floating-point precision")),
        "{result:?}"
    );
    assert_eq!(ds.head_commit().seq, before);
    assert!(
        ds.query("SELECT ?s WHERE { GRAPH <urn:precision:out> { ?s ?p ?o } }")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn algorithms_catalog_future_versions_refuse_dataset_open() {
    for content in [
        br#"{"format":3,"projections":{}}"#.as_slice(),
        br#"{"format":3,"futureShape":[1,2]}"#,
    ] {
        let (dir, ds) = persistent();
        ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
            .unwrap();
        drop(ds);
        std::fs::write(dir.path().join("db/algo.json"), content).unwrap();
        let result = Dataset::open(dir.path().join("db"));
        assert!(
            matches!(result, Err(sparkles::Error::Unsupported(_))),
            "future catalog was hidden by the facade fallback"
        );
        assert_eq!(
            std::fs::read(dir.path().join("db/algo.json")).unwrap(),
            content
        );
    }
}

#[test]
fn algorithms_catalog_malformed_current_stays_broken_without_overwrite() {
    for content in [b"{".as_slice(), br#"{"format":null,"projections":{}}"#, br#"{"format":1,"projections":{"bad":{"revision":1,"updated":"fixture","definition":{"direction":"sideways"}}}}"#] {
        let (dir,ds)=persistent();drop(ds);
        let path=dir.path().join("db/algo.json");std::fs::write(&path,content).unwrap();
        let ds=Dataset::open(dir.path().join("db")).unwrap();
        assert!(ds.algorithms().projections().list().is_empty());
        assert!(matches!(ds.algorithms().projections().put("valid",sparkles::algo::catalog::ProjectionDef::default(),None,None),Err(sparkles::Error::Conflict(_))));
        ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }").unwrap();
        assert_eq!(std::fs::read(path).unwrap(),content);
    }
}

#[cfg(feature = "backup")]
#[test]
fn algorithms_catalog_backup_restore_and_clone_preserve_revision_and_definition() {
    use sparkles::algo::catalog::ProjectionDef;
    use sparkles::backup::{CreateOptions, OpenEnv, RepoConfig, RestoreOptions};
    let (dir, ds) = persistent();
    ds.update("INSERT DATA { <urn:s> <urn:p> <urn:o> }")
        .unwrap();
    let definition = ProjectionDef::from_json(
        serde_json::json!({"predicates":["urn:p"],"direction":"undirected","aggregate":"sum"}),
    )
    .unwrap();
    ds.algorithms()
        .projections()
        .put("named", definition.clone(), None, None)
        .unwrap();
    let (expected, created) = ds
        .algorithms()
        .projections()
        .put("named", definition, Some("roundtrip".into()), Some(1))
        .unwrap();
    assert!(!created);
    assert_eq!(expected.revision, 2);
    let raw = std::fs::read(dir.path().join("db/algo.json")).unwrap();
    let copy = dir.path().join("cloned");
    ds.clone_to_with(&copy, &Default::default(), &sparkles::task::Control::none())
        .unwrap();
    let cloned = Dataset::open(&copy).unwrap();
    assert_eq!(
        cloned.algorithms().projections().get("named"),
        Some(expected.clone())
    );
    assert_eq!(std::fs::read(copy.join("algo.json")).unwrap(), raw);
    let cfg = RepoConfig::from_url(
        "local",
        &format!("file://{}", dir.path().join("repository").display()),
    )
    .unwrap();
    let repo = sparkles::backup::open(&cfg, &OpenEnv::default()).unwrap();
    ds.backups(&repo)
        .create_with(
            &CreateOptions {
                name: "named-projection".into(),
                dataset_name: "catalog-fixture".into(),
                ..Default::default()
            },
            &sparkles::task::Control::none(),
        )
        .unwrap();
    let restored = dir.path().join("restored");
    sparkles::backup::blocking(&repo)
        .restore_to_dir("named-projection", &restored, &RestoreOptions::default())
        .unwrap();
    let restored_ds = Dataset::open(&restored).unwrap();
    assert_eq!(
        restored_ds.algorithms().projections().get("named"),
        Some(expected)
    );
    assert_eq!(std::fs::read(restored.join("algo.json")).unwrap(), raw);
}

#[test]
fn algorithms_catalog_duplicate_fields_stay_readable_and_read_only() {
    use sparkles::algo::catalog::ProjectionDef;
    for content in [
        br#"{"format":1,"projections":{"keep":{"revision":1,"updated":"fixture","definition":{}}},"projections":{}}"#.as_slice(),
        br#"{"projections":{"keep":{"revision":1,"updated":"fixture","definition":{"direction":"forward","direction":"backward"}}}}"#,
    ] {
        let (dir, ds) = persistent();
        drop(ds);
        let root = dir.path().join("db");
        let path = root.join("algo.json");
        std::fs::write(&path, content).unwrap();
        let permissions = std::fs::metadata(&path).unwrap().permissions();
        let entries = || {
            let mut names: Vec<_> = std::fs::read_dir(&root).unwrap().map(|e| e.unwrap().file_name()).collect();
            names.sort();
            names
        };
        let before = entries();
        let unchanged = || {
            assert_eq!(std::fs::read(&path).unwrap(), content);
            assert_eq!(std::fs::metadata(&path).unwrap().permissions(), permissions);
            assert_eq!(entries(), before);
        };
        let ds = Dataset::open(&root).unwrap();
        unchanged();
        let catalog = ds.algorithms().projections();
        assert!(catalog.list().is_empty());
        assert!(matches!(catalog.put("new", ProjectionDef::default(), None, None), Err(sparkles::Error::Conflict(_))), "duplicate catalog must refuse a real facade put");
        unchanged();
        for name in ["keep", "missing"] {
            assert!(matches!(catalog.delete(name, None), Err(sparkles::Error::Conflict(_))));
            unchanged();
        }
        assert!(ds.ask("ASK { <http://ex.org/a> <http://ex.org/p> 1 }").unwrap());
        ds.update("INSERT DATA { <urn:readable> <urn:p> <urn:o> }").unwrap();
        unchanged();
    }
}

/// The objects measured at one past commit are not served for another: past snapshots
/// share a version, so the cache keys them by commit too.
#[test]
fn predicate_objects_of_past_commits_are_their_own() {
    use sparkles::history::HistoryOptions;
    use sparkles::schema::{GraphSelection, SchemaOptions};
    let (_dir, ds) = persistent();
    let ints = ds.head_commit().seq;
    ds.update(
        "DELETE WHERE { ?s <http://ex.org/p> ?o } ; INSERT DATA { <http://ex.org/a> <http://ex.org/p> <http://ex.org/x> }",
    )
    .unwrap();
    let iris = ds.head_commit().seq;
    ds.update("INSERT DATA { <http://ex.org/z> <http://ex.org/q> 1 }")
        .unwrap();
    let o = HistoryOptions {
        cancel: None,
        deadline: None,
    };
    let opts = SchemaOptions {
        graph: GraphSelection::Union,
        ..Default::default()
    };
    let objects = |seq: u64| {
        let (snap, _) = ds.store().snapshot_at(&At::Commit(seq), &o).unwrap();
        ds.schema()
            .predicate_objects_at(&snap, "http://ex.org/p", &opts, 1000)
            .unwrap()
            .unwrap()
            .objects
            .clone()
    };
    let a = objects(ints);
    assert!(a.iri.is_none() && !a.literals.is_empty(), "{a:?}");
    let b = objects(iris);
    assert!(b.iri.is_some() && b.literals.is_empty(), "{b:?}");
}
