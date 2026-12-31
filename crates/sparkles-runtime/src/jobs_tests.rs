use super::*;

#[test]
fn settings_and_cursor_pages_match_the_closed_job_schemas() {
    let ds = sparkles::Dataset::memory();
    let jobs = ds.jobs();
    let config = serde_json::from_value(json!({
        "format": 1, "profile": 1, "enabled": true,
        "maxQueuedPerPrincipal": 2, "maxRetainedPerPrincipal": 3,
        "definitions": {"collect": {"kind": "quads", "graphs": ["urn:g"]}}
    }))
    .unwrap();
    let status = settings_json(jobs.configure(&config).unwrap());
    let doc = crate::openapi::build("test");
    let check = |name: &str, body: &J| {
        let schema = &doc["components"]["schemas"][name];
        assert_eq!(
            sparkles_openapi::mismatch(&doc, schema, body, "$"),
            None,
            "{body}"
        );
    };
    check("JobsSettingsStatus", &status);
    assert_eq!(status["terminalRetentionMs"], sparkles::jobs::RETENTION_MS);
    assert_eq!(status["settings"]["maxQueuedPerPrincipal"], 2);
    assert_eq!(status["settings"]["maxRetainedPerPrincipal"], 3);
    let user = Caller::admin(crate::evidence::principal_iri(&Principal::local()));
    for key in ["first", "second"] {
        jobs.submit(&Submission::new("collect", J::Null, key), &user)
            .unwrap();
    }
    let filter = ListFilter {
        limit: Some(1),
        ..Default::default()
    };
    let first = json!(jobs.list_page(&filter, &user, None).unwrap());
    check("JobRuns", &first);
    let cursor = first["nextCursor"].as_u64().unwrap();
    let last = json!(jobs.list_page(&filter, &user, Some(cursor)).unwrap());
    check("JobRuns", &last);
    assert!(last.get("nextCursor").is_none());
    assert_ne!(first["runs"][0]["id"], last["runs"][0]["id"]);
    let list = &doc["paths"]["/api/v1/datasets/{ds}/jobs"]["get"];
    assert!(
        list["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["name"] == "cursor"
                && p["in"] == "query"
                && p["schema"]["type"] == "integer")
    );
}

#[tokio::test]
async fn analysis_get_and_list_hide_runs_after_access_changes() {
    use crate::auth::{Access, Grants, Scheme};
    use sparkles::jobs::Definition;

    let dir = tempfile::tempdir().unwrap();
    let st =
        Arc::new(AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap());
    let ds = st.create("d", crate::state::DbType::Persistent).unwrap();
    let jobs = ds.dataset.jobs();
    let principal = |name: &str, level| {
        Principal::new(
            Kind::User,
            name,
            Scheme::Basic,
            Access::of(Grants {
                datasets: vec![("d".into(), level)],
                ..Default::default()
            }),
        )
    };
    let alice = principal("alice", Level::Admin);
    let bob = principal("bob", Level::Admin);
    let owner = caller(&st, "d", &alice);
    let configure = |p: &Principal| {
        let mut settings = Settings {
            enabled: true,
            ..Default::default()
        };
        settings.definitions.insert(
            "count".into(),
            Definition::analysis(
                crate::evidence::principal_iri(p).as_str().into(),
                vec!["urn:g".into()],
            ),
        );
        jobs.configure(&settings).unwrap();
    };
    configure(&alice);
    jobs.submit(
        &Submission::new("count", json!({"executor":{"kind":"count"}}), "private"),
        &owner,
    )
    .unwrap();
    let c = jobs.claim(&[], &owner).unwrap().unwrap();
    let candidate = jobs
        .compute_analysis(&c, &owner, &sparkles::task::Control::none())
        .unwrap();
    jobs.publish_analysis(&c, Uuid::new_v4(), &candidate, &owner)
        .unwrap();
    let check = async |p: Principal, visible: bool| {
        let response = get_run(
            State(st.clone()),
            Path(("d".into(), c.run.to_string())),
            Extension(p.clone()),
        )
        .await;
        if visible {
            assert!(response.ok().unwrap().0["analysis"].is_object());
        } else {
            assert!(matches!(response, Err(e) if e.0 == StatusCode::NOT_FOUND));
        }
        let page = list(
            State(st.clone()),
            Path("d".into()),
            Query(ListQuery::default()),
            Extension(p),
        )
        .await
        .ok()
        .unwrap()
        .0;
        assert_eq!(page["runs"].as_array().unwrap().len(), usize::from(visible));
        assert!(page.get("nextCursor").is_none());
    };
    check(alice.clone(), true).await;
    check(bob.clone(), false).await;
    check(alice.clone().hiding_graphs(&["urn:g".into()]), false).await;
    check(principal("alice", Level::Read), false).await;
    configure(&bob);
    check(alice, false).await;
    check(bob, false).await;
}

#[tokio::test]
async fn conditional_requests_are_fenced_by_the_store() {
    use sparkles::jobs::Definition;
    let dir = tempfile::tempdir().unwrap();
    let st =
        Arc::new(AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap());
    let ds = st.create("d", crate::state::DbType::Persistent).unwrap();
    let jobs = ds.dataset.jobs();
    let me = caller(&st, "d", &Principal::local());
    let other = Caller::admin(oxrdf::NamedNode::new_unchecked("urn:analyst"));
    let define = |owner: &Caller, graph: &str| {
        let mut settings = Settings {
            enabled: true,
            ..Default::default()
        };
        settings.definitions.insert(
            "count".into(),
            Definition::analysis(owner.principal.as_str().into(), vec![graph.into()]),
        );
        settings
    };
    let put = async |settings: &Settings, expect: J| {
        let mut body = json!(settings);
        body["expect"] = expect;
        let bytes = serde_json::to_vec(&body).unwrap();
        put_settings(State(st.clone()), Path("d".into()), AdminBody(bytes.into())).await
    };
    jobs.configure(&define(&other, "urn:g")).unwrap();
    let read = jobs.settings().unwrap();
    let plan = json!({"executor":{"kind":"count"}});
    let private = jobs
        .submit(&Submission::new("count", plan.clone(), "private"), &other)
        .unwrap()
        .run;
    // the caller cannot see the run, and its edit is still refused
    assert!(jobs.get(private, &me).unwrap().is_none());
    let edited = define(&me, "urn:more");
    let expect = json!({"revision": read.revision, "idleAnalysis": "count"});
    let refused = put(&edited, expect.clone()).await;
    assert!(matches!(refused, Err(e) if e.0 == StatusCode::CONFLICT));
    assert_eq!(jobs.settings().unwrap(), read);
    let unknown = put(&edited, json!({"idle": "count"})).await;
    assert!(matches!(unknown, Err(e) if e.0 == StatusCode::BAD_REQUEST));
    jobs.cancel(private, &me).unwrap();
    assert!(put(&edited, expect.clone()).await.is_ok());
    let stale = put(&edited, expect).await;
    assert!(matches!(stale, Err(e) if e.0 == StatusCode::CONFLICT));

    let revision = jobs.settings().unwrap().revisions["count"].clone();
    let post = async |key: &str, revision: &str, predecessor: Uuid| {
        let body = json!({
            "definition": "count", "payload": plan, "idempotencyKey": key,
            "expectedRevision": revision, "expectedPredecessor": predecessor,
        });
        let bytes = serde_json::to_vec(&body).unwrap();
        submit(
            State(st.clone()),
            Path("d".into()),
            Extension(Principal::local()),
            AdminBody(bytes.into()),
        )
        .await
    };
    for (revision, predecessor) in [
        (revision.as_str(), Uuid::new_v4()),
        ("sha256:other", private),
    ] {
        let refused = post("next", revision, predecessor).await;
        assert!(matches!(refused, Err(e) if e.0 == StatusCode::CONFLICT));
    }
    let accepted = post("next", &revision, private).await.ok().unwrap();
    assert_eq!(accepted.status(), StatusCode::ACCEPTED);

    // a removed definition conflicts only with a request that names its revision
    let mut removed = jobs.settings().unwrap().settings;
    removed.definitions.clear();
    jobs.configure(&removed).unwrap();
    let refused = post("removed", &revision, private).await;
    assert!(matches!(refused, Err(e) if e.0 == StatusCode::CONFLICT));
    let body = json!({"definition": "count", "payload": plan, "idempotencyKey": "removed"});
    let refused = submit(
        State(st.clone()),
        Path("d".into()),
        Extension(Principal::local()),
        AdminBody(serde_json::to_vec(&body).unwrap().into()),
    )
    .await;
    assert!(matches!(refused, Err(e) if e.0 == StatusCode::NOT_FOUND));
}

#[tokio::test]
async fn an_admin_can_cancel_a_private_lease_without_inspecting_it() {
    use sparkles::jobs::Definition;
    let dir = tempfile::tempdir().unwrap();
    let st =
        Arc::new(AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap());
    let ds = st.create("d", crate::state::DbType::Persistent).unwrap();
    let jobs = ds.dataset.jobs();
    let owner = Caller::admin(oxrdf::NamedNode::new_unchecked("urn:analyst"));
    let mut settings = Settings {
        enabled: true,
        ..Default::default()
    };
    settings.definitions.insert(
        "private".into(),
        Definition::analysis(owner.principal.as_str().into(), vec!["urn:private".into()]),
    );
    jobs.configure(&settings).unwrap();
    jobs.submit(
        &Submission::new("private", json!({"executor":{"kind":"count"}}), "private"),
        &owner,
    )
    .unwrap();
    let lease = jobs.claim(&[], &owner).unwrap().unwrap();
    let admin = Principal::local();
    let path = || Path(("d".into(), lease.run.to_string()));
    let response = cancel(State(st.clone()), path(), Extension(admin.clone()))
        .await
        .ok()
        .unwrap()
        .0;
    let doc = crate::openapi::build("test");
    assert_eq!(
        sparkles_openapi::mismatch(
            &doc,
            &doc["components"]["schemas"]["JobRun"],
            &response,
            "$"
        ),
        None
    );
    assert_eq!(response["id"], lease.run.to_string());
    assert_eq!(response["state"], "cancelled");
    for field in [
        "definition",
        "revision",
        "kind",
        "principal",
        "payloadDigest",
    ] {
        assert_eq!(response[field], "");
    }
    for field in ["analysis", "attempt", "checkpoint", "publication", "reason"] {
        assert!(response.get(field).is_none());
    }
    assert_eq!(response["inputs"], json!([]));
    assert!(
        matches!(get_run(State(st), path(), Extension(admin)).await, Err(e) if e.0 == StatusCode::NOT_FOUND)
    );
    assert!(
        jobs.renew(lease.run, &lease.token, None, None, &owner)
            .is_err()
    );
    let full = jobs.get(lease.run, &owner).unwrap().unwrap();
    assert_eq!(full.state, RunState::Cancelled);
    assert_eq!(full.definition, "private");
    assert_eq!(json!(full)["attempt"]["state"], "cancelled");
    assert!(ds.store.source_holds().unwrap().is_empty());
}

#[test]
fn analysis_kind_is_private_and_its_run_matches_the_wire_contract() {
    use sparkles::jobs::{Definition, KIND_ANALYSIS};
    let ds = sparkles::Dataset::memory();
    let jobs = ds.jobs();
    let owner = Caller::admin(crate::evidence::principal_iri(&Principal::local()));
    let mut settings = Settings {
        enabled: true,
        ..Default::default()
    };
    settings.definitions.insert(
        "count".into(),
        Definition::analysis(owner.principal.as_str().into(), vec!["urn:scope".into()]),
    );
    let status = settings_json(jobs.configure(&settings).unwrap());
    let doc = crate::openapi::build("test");
    assert_eq!(
        sparkles_openapi::mismatch(
            &doc,
            &doc["components"]["schemas"]["JobsSettingsStatus"],
            &status,
            "$"
        ),
        None
    );
    assert!(matches!(generic_claim_definitions(&jobs, &[]), Ok(None)));
    assert!(generic_claim_definitions(&jobs, &["count".into()]).is_err());
    jobs.submit(
        &Submission::new("count", json!({"executor":{"kind":"count"}}), "start"),
        &owner,
    )
    .unwrap();
    let c = jobs
        .claim_kind_with_fence(&[], &owner, KIND_ANALYSIS, |_, _| Ok(Some(())))
        .unwrap()
        .unwrap();
    let candidate = jobs
        .compute_analysis(&c, &owner, &sparkles::task::Control::none())
        .unwrap();
    jobs.publish_analysis(&c, Uuid::new_v4(), &candidate, &owner)
        .unwrap();
    let mut run = json!(jobs.get(c.run, &owner).unwrap().unwrap());
    run["analysis"] = json!(jobs.analysis_status(c.run, &owner).unwrap().unwrap());
    assert_eq!(
        sparkles_openapi::mismatch(&doc, &doc["components"]["schemas"]["JobRun"], &run, "$"),
        None
    );
}
