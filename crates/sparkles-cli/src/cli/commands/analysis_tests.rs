use super::*;

fn target(ds: &sparkles::Dataset) -> Target {
    Target::Local(ds.jobs())
}

fn count(name: &str) -> AnalysisCmd {
    AnalysisCmd::Run {
        name: name.into(),
        plan: PlanArgs::default(),
        idempotency_key: None,
        wait: None,
    }
}

fn defined(ds: &sparkles::Dataset, name: &str, graphs: &[&str]) -> Result<J> {
    let graphs: Vec<String> = graphs.iter().map(|g| g.to_string()).collect();
    Ok(define(&target(ds), name, &graphs, None)?.0)
}

#[test]
fn the_caller_principal_follows_the_server_encoding() {
    for (who, iri) in [
        (json!({"kind": "local"}), "local"),
        (json!({"kind": "anonymous"}), "anonymous"),
        (json!({"kind": "user", "name": "ann lee"}), "user:ann%20lee"),
        (
            json!({"kind": "oidc", "name": "a/b@example.org"}),
            "oidc:a%2Fb@example.org",
        ),
        (
            json!({"kind": "token", "name": "tok_1", "owner": "user:bob"}),
            "user:bob",
        ),
    ] {
        assert_eq!(
            caller_principal(&who).unwrap(),
            format!("urn:x-sparkles:principal:{iri}")
        );
    }
    assert!(caller_principal(&json!({"kind": "user"})).is_none());
}

#[test]
fn reconciliation_depends_on_the_state_revision_and_freshness() {
    let run = |state: &str, freshness: &str| {
        json!({"id": Uuid::nil(), "state": state,
                   "analysis": {"freshness": freshness, "manifest": {"jobRevision": "r1"}}})
    };
    let decide = |run: &J| next("a", run, &json!("r1"));
    assert_eq!(decide(&run("queued", "unknown")).unwrap(), Next::Pending);
    assert_eq!(decide(&run("retry-wait", "stale")).unwrap(), Next::Pending);
    assert_eq!(decide(&run("succeeded", "current")).unwrap(), Next::Current);
    for (state, freshness) in [
        ("succeeded", "stale"),
        ("succeeded", "unknown"),
        ("failed", "unknown"),
        ("cancelled", "unknown"),
    ] {
        assert_eq!(decide(&run(state, freshness)).unwrap(), Next::Recompute);
    }
    let changed = next("a", &run("succeeded", "stale"), &json!("r2")).unwrap_err();
    assert!(changed.to_string().contains("analysis run"), "{changed}");
}

#[test]
fn a_definition_keeps_other_jobs_and_refuses_unsafe_changes() {
    let dir = tempfile::tempdir().unwrap();
    let ds = sparkles::Dataset::open(dir.path()).unwrap();
    ds.update("INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 1 } }")
        .unwrap();
    let out = defined(&ds, "facts", &["urn:g"]).unwrap();
    assert_eq!(out["changed"], true);
    assert_eq!(out["definition"]["submitters"][0], LOCAL_PRINCIPAL);
    let revision = ds.jobs().settings().unwrap().revision;
    assert_eq!(defined(&ds, "facts", &["urn:g"]).unwrap()["changed"], false);
    assert_eq!(ds.jobs().settings().unwrap().revision, revision);

    // the policy of an existing definition and the other definitions are kept
    let mut settings = ds.jobs().settings().unwrap().settings;
    settings.definitions.get_mut("facts").unwrap().lease_ms = 5_000;
    settings
        .definitions
        .insert("collect".into(), Definition::quads(vec!["urn:c".into()]));
    ds.jobs().configure(&settings).unwrap();
    defined(&ds, "facts", &["urn:g", "urn:h"]).unwrap();
    let settings = ds.jobs().settings().unwrap().settings;
    assert_eq!(settings.definitions["facts"].lease_ms, 5_000);
    assert_eq!(settings.definitions["facts"].graphs, ["urn:g", "urn:h"]);
    assert!(settings.definitions.contains_key("collect"));
    assert!(defined(&ds, "collect", &["urn:g"]).is_err());

    // a queued run would be stranded under the old revision
    let plan = PlanArgs::default().plan().unwrap();
    let def = &settings.definitions["facts"];
    target(&ds).submit("facts", def, &plan, "k", None).unwrap();
    let e = defined(&ds, "facts", &["urn:g"]).unwrap_err();
    assert!(e.to_string().contains("queued"), "{e}");
}

#[test]
fn disabled_jobs_are_not_enabled_by_a_definition() {
    let dir = tempfile::tempdir().unwrap();
    let ds = sparkles::Dataset::open(dir.path()).unwrap();
    defined(&ds, "facts", &["urn:g"]).unwrap();
    let mut settings = ds.jobs().settings().unwrap().settings;
    settings.enabled = false;
    ds.jobs().configure(&settings).unwrap();
    let e = defined(&ds, "more", &["urn:g"]).unwrap_err();
    assert!(e.to_string().contains("disabled"), "{e}");
}

#[test]
fn local_analyses_run_go_stale_and_reconcile() {
    let dir = tempfile::tempdir().unwrap();
    let ds = sparkles::Dataset::open(dir.path()).unwrap();
    ds.update("INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 1, 2 ; <urn:q> 3 } }")
        .unwrap();
    let t = target(&ds);
    let results = AnalysisCmd::Results {
        name: "facts".into(),
    };
    let reconcile = AnalysisCmd::Reconcile {
        name: "facts".into(),
        wait: None,
    };
    assert!(execute(&t, &count("facts")).is_err(), "not defined");
    defined(&ds, "facts", &["urn:g"]).unwrap();
    assert!(execute(&t, &results).is_err(), "no result yet");
    assert!(execute(&t, &reconcile).is_err(), "no run yet");

    let predicate = AnalysisCmd::Run {
        name: "facts".into(),
        plan: PlanArgs {
            predicate: Some("urn:p".into()),
            ..Default::default()
        },
        idempotency_key: Some("first".into()),
        wait: None,
    };
    let (first, why) = execute(&t, &predicate).unwrap();
    assert_eq!(why, None);
    assert_eq!(first["run"]["state"], "succeeded");
    assert_eq!(
        first["run"]["analysis"]["assessment"]["conclusion"],
        json!({"kind": "count", "value": 2})
    );
    assert_eq!(first["job"]["run"], first["run"]["id"]);
    // a repeated key returns the same run
    let (again, _) = execute(&t, &predicate).unwrap();
    assert_eq!(again["run"]["id"], first["run"]["id"]);

    let (out, _) = execute(&t, &reconcile).unwrap();
    assert_eq!(out["action"], "current");
    assert_eq!(out["run"]["id"], first["run"]["id"]);

    ds.update("INSERT DATA { GRAPH <urn:g> { <urn:b> <urn:p> 1 } }")
        .unwrap();
    let (out, _) = execute(&t, &results).unwrap();
    assert_eq!(out["freshness"], "stale");
    assert_eq!(out["assessment"]["conclusion"]["value"], 2);
    assert!(text(&out).starts_with("facts: count 2, stale at commit"));

    let (out, why) = execute(&t, &reconcile).unwrap();
    assert_eq!((out["action"].as_str(), why), (Some("recompute"), None));
    assert_ne!(out["run"]["id"], first["run"]["id"]);
    let (out, _) = execute(&t, &results).unwrap();
    assert_eq!(out["freshness"], "current");
    assert_eq!(out["assessment"]["conclusion"]["value"], 3);

    // the superseded run stays readable by its id
    let id = run_id(&first["run"]["id"]).unwrap();
    let status = AnalysisCmd::Status {
        name: "facts".into(),
        run: Some(id),
    };
    let (out, _) = execute(&t, &status).unwrap();
    assert_eq!(out["run"]["analysis"]["freshness"], "superseded");

    // a changed definition needs its own plan
    defined(&ds, "facts", &["urn:g", "urn:h"]).unwrap();
    let e = execute(&t, &reconcile).unwrap_err();
    assert!(e.to_string().contains("changed"), "{e}");
    let (out, _) = execute(&t, &count("facts")).unwrap();
    assert_eq!(
        out["run"]["analysis"]["assessment"]["conclusion"]["value"],
        4
    );
}

#[test]
fn a_wait_is_checked_when_the_command_is_parsed() {
    assert_eq!(wait_seconds("1.5"), Ok(Duration::from_millis(1500)));
    assert_eq!(wait_seconds("0"), Ok(Duration::ZERO));
    for bad in ["-1", "NaN", "inf", "1e300", "86401", "soon", ""] {
        assert!(wait_seconds(bad).is_err(), "{bad}");
    }
}

/// `facts` with its first run evaluated.
fn evaluated(ds: &sparkles::Dataset) -> Uuid {
    ds.update("INSERT DATA { GRAPH <urn:g> { <urn:a> <urn:p> 1 } }")
        .unwrap();
    defined(ds, "facts", &["urn:g"]).unwrap();
    let (out, why) = execute(&target(ds), &count("facts")).unwrap();
    assert_eq!(why, None);
    run_id(&out["run"]["id"]).unwrap()
}

fn facts(ds: &sparkles::Dataset) -> Definition {
    ds.jobs().settings().unwrap().settings.definitions["facts"].clone()
}

#[test]
fn a_replayed_run_leaves_the_pending_one_alone() {
    let dir = tempfile::tempdir().unwrap();
    let ds = sparkles::Dataset::open(dir.path()).unwrap();
    evaluated(&ds);
    let t = target(&ds);
    let keyed = AnalysisCmd::Run {
        name: "facts".into(),
        plan: PlanArgs::default(),
        idempotency_key: Some("again".into()),
        wait: None,
    };
    let (first, _) = execute(&t, &keyed).unwrap();
    let plan = PlanArgs::default().plan().unwrap();
    let def = facts(&ds);
    let pending = t.submit("facts", &def, &plan, "pending", None).unwrap();
    let (replayed, why) = execute(&t, &keyed).unwrap();
    assert_eq!(why, None);
    assert_eq!(replayed["run"]["id"], first["run"]["id"]);
    let id = run_id(&pending["id"]).unwrap();
    let state = || t.get(id, LOCAL_PRINCIPAL).unwrap()["state"].clone();
    assert_eq!(state(), "queued");
    // evaluating the requested run leases that run
    let (view, why) = t.finish("facts", &def, pending, None).unwrap();
    assert_eq!((view["id"].as_str(), why), (Some(&*id.to_string()), None));
    assert_eq!(state(), "succeeded");
}

#[test]
fn a_reconciliation_does_not_replace_a_newer_plan() {
    let dir = tempfile::tempdir().unwrap();
    let ds = sparkles::Dataset::open(dir.path()).unwrap();
    let inspected = evaluated(&ds);
    let t = target(&ds);
    let def = facts(&ds);
    // another client evaluates another plan after this one read the newest run
    let newer = AnalysisCmd::Run {
        name: "facts".into(),
        plan: PlanArgs {
            predicate: Some("urn:q".into()),
            ..Default::default()
        },
        idempotency_key: None,
        wait: None,
    };
    let (newer, _) = execute(&t, &newer).unwrap();
    let plan = PlanArgs::default().plan().unwrap();
    let e = t
        .submit("facts", &def, &plan, "late", Some(inspected))
        .unwrap_err();
    assert!(e.to_string().contains("predecessor"), "{e}");
    let newest = t.newest("facts", LOCAL_PRINCIPAL).unwrap().unwrap();
    assert_eq!(json!(newest), newer["run"]["id"]);

    // the name now belongs to another kind, which would accept any payload
    let mut settings = ds.jobs().settings().unwrap().settings;
    settings
        .definitions
        .insert("facts".into(), Definition::quads(vec!["urn:g".into()]));
    ds.jobs().configure(&settings).unwrap();
    assert!(t.submit("facts", &def, &plan, "late", None).is_err());
    let any = Default::default();
    let runs = ds.jobs().list(&any, &owner(LOCAL_PRINCIPAL).unwrap());
    assert!(runs.unwrap().iter().all(|r| r.kind == KIND_ANALYSIS));
}

#[test]
fn runs_from_before_the_name_was_an_analysis_are_not_its_results() {
    use sparkles::jobs::Publication;
    let dir = tempfile::tempdir().unwrap();
    let ds = sparkles::Dataset::open(dir.path()).unwrap();
    let jobs = ds.jobs();
    let mut settings = Settings {
        enabled: true,
        ..Default::default()
    };
    settings
        .definitions
        .insert("facts".into(), Definition::quads(vec!["urn:g".into()]));
    jobs.configure(&settings).unwrap();
    let caller = owner(LOCAL_PRINCIPAL).unwrap();
    let old = jobs
        .submit(&Submission::new("facts", json!({}), "old"), &caller)
        .unwrap()
        .run;
    let lease = jobs.claim(&[], &caller).unwrap().unwrap();
    jobs.publish(
        old,
        &lease.token,
        &Publication::new(Uuid::new_v4()),
        &caller,
    )
    .unwrap();
    settings.definitions.clear();
    jobs.configure(&settings).unwrap();
    defined(&ds, "facts", &["urn:g"]).unwrap();
    let t = target(&ds);
    let results = AnalysisCmd::Results {
        name: "facts".into(),
    };
    let status = |run| AnalysisCmd::Status {
        name: "facts".into(),
        run,
    };
    let e = execute(&t, &results).unwrap_err();
    assert!(e.to_string().contains("no installed result"), "{e}");
    assert!(execute(&t, &status(None)).unwrap().0["run"].is_null());
    let e = execute(&t, &status(Some(old))).unwrap_err();
    assert!(e.to_string().contains("not a visible analysis"), "{e}");

    // a failed or pending successor leaves the installed result in place
    let (first, _) = execute(&t, &count("facts")).unwrap();
    let plan = PlanArgs::default().plan().unwrap();
    t.submit("facts", &facts(&ds), &plan, "next", None).unwrap();
    let (out, _) = execute(&t, &results).unwrap();
    assert_eq!(out["job"]["run"], first["run"]["id"]);
}

/// A server that accepts connections and never answers cannot hold `--wait`.
#[cfg(feature = "auth")]
#[test]
fn a_silent_server_does_not_outlast_the_wait() {
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", silent.local_addr().unwrap());
    let t = Target::Remote {
        remote: crate::remote::Remote::open(Some(&url), false).unwrap(),
        dataset: "ds".into(),
    };
    let def = Definition::analysis(LOCAL_PRINCIPAL.into(), vec!["urn:g".into()]);
    let receipt = |state: &str| json!({"id": Uuid::nil(), "state": state});
    let start = Instant::now();
    let e = t
        .finish(
            "facts",
            &def,
            receipt("queued"),
            Some(Duration::from_millis(200)),
        )
        .unwrap_err();
    assert!(e.to_string().contains("--wait"), "{e}");
    // a wait of zero answers with the receipt and asks nothing
    let now = |state| {
        t.finish("facts", &def, receipt(state), Some(Duration::ZERO))
            .unwrap()
    };
    assert_eq!(now("queued"), (receipt("queued"), None));
    let (_, why) = now("failed");
    assert!(why.unwrap().contains("failed"));
    silent.set_nonblocking(true).unwrap();
    while silent.accept().is_ok() {}
    now("queued");
    assert!(silent.accept().is_err(), "a wait of zero asked the server");
    let out = run_report(&t, "facts", "run", receipt("queued")).unwrap();
    let id = Uuid::nil();
    assert_eq!(
        text(&out),
        format!("facts: run {id} queued\njob: /api/v1/datasets/ds/jobs/{id}\n")
    );
    assert!(start.elapsed() < Duration::from_secs(20));
}

#[test]
fn reports_print_their_state_and_links() {
    let id = Uuid::nil();
    let out = json!({
        "name": "facts",
        "run": {"id": id, "state": "failed", "reason": "refused",
                "analysis": {"freshness": "unknown", "checkedCommit": 4, "assessment": null}},
        "job": {"run": id, "href": format!("/api/v1/datasets/ds/jobs/{id}")},
    });
    assert_eq!(
        text(&out),
        format!(
            "facts: run {id} failed, unknown at commit 4\nreason: refused\njob: /api/v1/datasets/ds/jobs/{id}\n"
        )
    );
    assert_eq!(
        ended(&out["run"]),
        format!("analysis run {id} is failed (refused)")
    );
    assert_eq!(
        text(
            &json!({"name": "a", "definition": {"graphs": ["urn:g"], "submitters": ["urn:o"]},
                         "run": null})
        ),
        "a: reads urn:g as urn:o\nno runs\n"
    );
}
