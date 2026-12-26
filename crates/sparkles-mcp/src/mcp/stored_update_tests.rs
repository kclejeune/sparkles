//! Stored updates and private stored queries as MCP tools (C16 item 39): the branch a
//! stored update writes, its write arguments, its result and annotations, and what other
//! callers learn of a private query.

use super::*;
use crate::auth::{Access, Grants, Kind as PrincipalKind, Level, Principal, Restricted, Scheme};
use std::sync::atomic::AtomicBool;
use std::time::Instant;

const MARK: &str = r#"{
  "kind": "update",
  "query": "PREFIX ex: <http://ex.org/>\nINSERT { ?s ex:done true } WHERE { ?s a ex:Person FILTER(?s = ?item) }",
  "parameters": { "item": { "type": "iri" } }
}"#;

/// A writable server with dataset `t`, its branch `dev`, and the stored update `mark`.
pub(super) fn writable() -> McpServer {
    let cfg = McpConfig {
        allow_update: true,
        ..McpConfig::default()
    };
    let mut st = AppState::standalone(StoreOptions::default(), cfg.max_timeout);
    st.read_only = false;
    let st = Arc::new(st);
    let ds = st.attach("t", DbType::Mem, None).unwrap();
    load(&ds, FIXTURE);
    ds.store.create_branch("dev", &Default::default()).unwrap();
    let d: sparkles::stored::Definition = serde_json::from_str(MARK).unwrap();
    ds.queries
        .put(
            "mark",
            d,
            sparkles::stored::Change::default(),
            sparkles::stored::Viewer::TRUSTED,
        )
        .unwrap();
    McpServer::new(st, cfg)
}

pub(super) fn user(name: &str, grants: Vec<Restricted>) -> Principal {
    let access = Access::of(Grants {
        restricted: grants,
        ..Default::default()
    });
    Principal::new(PrincipalKind::User, name, Scheme::Basic, access)
}

pub(super) fn grant(level: Level, branches: Option<Vec<String>>) -> Restricted {
    Restricted {
        dataset: "t".into(),
        level,
        graphs: None,
        endpoints: None,
        lifts: Vec::new(),
        branches,
        server_models: false,
        views: Vec::new(),
    }
}

pub(super) fn call_for(principal: Principal) -> Call {
    Call {
        arrived: Instant::now(),
        cancel: Arc::new(AtomicBool::new(false)),
        request_id: "stored-update-test".into(),
        principal,
        headers: None,
        held: None,
        grant: None,
        preparation: None,
        stored_writes: None,
    }
}

pub(super) async fn run(
    s: &McpServer,
    p: &Principal,
    tool: &str,
    args: Value,
) -> Result<Value, ToolError> {
    match s
        .call(
            tool,
            args.as_object().cloned().unwrap(),
            call_for(p.clone()),
        )
        .await
    {
        Ok(Ok(Outcome::Structured(v))) => Ok(v),
        Ok(Ok(_)) => panic!("not structured"),
        Ok(Err(e)) => Err(e),
        Err(_) => panic!("unknown tool {tool}"),
    }
}

fn dev_head(s: &McpServer) -> u64 {
    let ds = s.state.get("t").unwrap();
    s.state
        .branch_dataset(&ds, "dev")
        .unwrap()
        .store
        .head_commit()
        .seq
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stored_update_writes_the_branch_it_names() {
    let s = writable();
    let writer = user("w", vec![grant(Level::Write, None)]);
    let (main0, dev0) = (head(&s, "t"), dev_head(&s));
    let out = run(
        &s,
        &writer,
        "t__mark",
        json!({"item": "<http://ex.org/alice>", "branch": "dev", "message": "mark alice"}),
    )
    .await
    .unwrap();
    assert_eq!(head(&s, "t"), main0, "main is untouched");
    assert_eq!(dev_head(&s), dev0 + 1);
    // the result of sparql_update
    assert_eq!(out["committed"], true, "{out}");
    assert!(out["commit"].is_u64(), "{out}");
    assert!(out["elapsedMs"].is_number(), "{out}");
    assert_eq!(out["branch"], "dev", "{out}");
    assert_eq!(out["message"], "mark alice", "{out}");
    // a write on main writes main
    run(
        &s,
        &writer,
        "t__mark",
        json!({"item": "<http://ex.org/bob>"}),
    )
    .await
    .unwrap();
    assert_eq!(head(&s, "t"), main0 + 1);

    // a caller that reads main and writes dev only
    let dev_writer = user(
        "d",
        vec![
            grant(Level::Read, None),
            grant(Level::Write, Some(vec!["dev".into()])),
        ],
    );
    let (main1, dev1) = (head(&s, "t"), dev_head(&s));
    run(
        &s,
        &dev_writer,
        "t__mark",
        json!({"item": "<http://ex.org/bob>", "branch": "dev"}),
    )
    .await
    .unwrap();
    assert_eq!(head(&s, "t"), main1);
    assert_eq!(dev_head(&s), dev1 + 1);
    let e = run(
        &s,
        &dev_writer,
        "t__mark",
        json!({"item": "<http://ex.org/alice>"}),
    )
    .await
    .unwrap_err();
    assert_eq!(&*e.code, "forbidden", "{}", e.message);
    assert_eq!(head(&s, "t"), main1);
}

#[tokio::test(flavor = "multi_thread")]
async fn stored_update_arguments_are_checked() {
    let s = writable();
    let writer = user("w", vec![grant(Level::Write, None)]);
    let main0 = head(&s, "t");
    for bad in [
        json!({"item": "<http://ex.org/alice>", "dryRun": "true"}),
        json!({"item": "<http://ex.org/alice>", "ifHead": "1"}),
        json!({"item": "<http://ex.org/alice>", "timeoutSeconds": "5"}),
        json!({"item": "<http://ex.org/alice>", "message": 3}),
        json!({"item": "<http://ex.org/alice>", "changes": 5}),
    ] {
        let e = run(&s, &writer, "t__mark", bad.clone()).await.unwrap_err();
        assert_eq!(&*e.code, "bad-argument", "{bad}: {}", e.message);
        assert_eq!(head(&s, "t"), main0, "{bad}");
    }
    // a dry run writes nothing and lists the changes asked for
    let out = run(
        &s,
        &writer,
        "t__mark",
        json!({"item": "<http://ex.org/alice>", "dryRun": true, "changes": 5}),
    )
    .await
    .unwrap();
    assert_eq!(out["dryRun"], true, "{out}");
    assert_eq!(head(&s, "t"), main0);
    // ifHead
    let e = run(
        &s,
        &writer,
        "t__mark",
        json!({"item": "<http://ex.org/alice>", "ifHead": main0 + 5}),
    )
    .await
    .unwrap_err();
    assert_eq!(&*e.code, "precondition-failed", "{}", e.message);
    assert_eq!(head(&s, "t"), main0);
}

#[tokio::test(flavor = "multi_thread")]
async fn readers_do_not_get_stored_update_tools() {
    let s = writable();
    let reader = user("r", vec![grant(Level::Read, None)]);
    assert!(s.stored_tool(&reader, "t__mark").is_none());
    let writer = user("w", vec![grant(Level::Write, None)]);
    let t = s.stored_tool(&writer, "t__mark").unwrap();
    assert_eq!(t.kind, sparkles::stored::Kind::Update);
}

#[tokio::test(flavor = "multi_thread")]
async fn stored_update_tools_are_annotated_as_writes() {
    let s = writable();
    let mut c = Client::start(s);
    let r = c.request(2, "tools/list", json!({"_meta": m()})).await;
    let tools = r["result"]["tools"].as_array().unwrap();
    let t = tools.iter().find(|t| t["name"] == "t__mark").unwrap();
    assert_eq!(t["annotations"]["readOnlyHint"], false, "{t}");
    assert_eq!(t["annotations"]["destructiveHint"], true, "{t}");
    assert!(t["inputSchema"]["properties"]["changes"].is_object(), "{t}");
}

#[tokio::test(flavor = "multi_thread")]
async fn private_queries_stay_with_their_owner() {
    let s = writable();
    let ds = s.state.get("t").unwrap();
    let mut d: sparkles::stored::Definition = serde_json::from_value(json!({
        "query": "PREFIX ex: <http://ex.org/>\nSELECT ?p WHERE { ?p a ex:Person }",
        "description": "secret people list",
        "questions": ["Who are the people?"],
        "visibility": "private"
    }))
    .unwrap();
    d.owner = Some("user:alice".into());
    ds.queries
        .put(
            "people",
            d,
            sparkles::stored::Change::default(),
            sparkles::stored::Viewer::user("user:alice"),
        )
        .unwrap();
    let alice = user("alice", vec![grant(Level::Read, None)]);
    let bob = user("bob", vec![grant(Level::Read, None)]);
    let admin = user("root", vec![grant(Level::Admin, None)]);
    // an OIDC login with the same name is another owner
    let oidc_alice = Principal::new(
        PrincipalKind::Oidc,
        "alice",
        Scheme::Session,
        Access::of(Grants {
            restricted: vec![grant(Level::Read, None)],
            ..Default::default()
        }),
    );
    assert!(s.stored_tool(&alice, "t__people").is_some());
    assert!(s.stored_tool(&bob, "t__people").is_none());
    assert!(s.stored_tool(&oidc_alice, "t__people").is_none());
    // a call admitted as the other kind than its tool has now is refused, and one admitted
    // as its own kind runs
    for (admitted, refused) in [(Some(true), true), (Some(false), false), (None, false)] {
        let mut c = call_for(alice.clone());
        c.stored_writes = admitted;
        match s.call("t__people", serde_json::Map::new(), c).await {
            Ok(Err(e)) if refused => assert_eq!(e.status, 409, "{}", e.text()),
            Ok(Ok(_)) if !refused => {}
            Ok(Err(e)) => panic!("{admitted:?}: {}", e.text()),
            Ok(Ok(_)) => panic!("{admitted:?}: a mismatched call ran"),
            Err(_) => panic!("unknown tool"),
        }
    }
    // not even an admin is offered another owner's query as a tool
    assert!(s.stored_tool(&admin, "t__people").is_none());
    // similar_queries ranks only what the caller may see
    let out = run(
        &s,
        &bob,
        "similar_queries",
        json!({"dataset": "t", "question": "Who are the people?"}),
    )
    .await
    .unwrap();
    assert!(!out.to_string().contains("secret"), "{out}");
    let out = run(
        &s,
        &alice,
        "similar_queries",
        json!({"dataset": "t", "question": "Who are the people?"}),
    )
    .await
    .unwrap();
    assert!(out.to_string().contains("people"), "{out}");
    // and leaves out an update the caller is not offered
    let out = run(
        &s,
        &bob,
        "similar_queries",
        json!({"dataset": "t", "question": "mark item done"}),
    )
    .await
    .unwrap();
    assert!(!out.to_string().contains("mark"), "{out}");

    // a subscription to the resource of a private query tells its owner of a change, and
    // another caller nothing
    let uri = "sparkles://t/queries/people";
    let w = crate::mcp::notify::Watch {
        tools: false,
        resources: false,
        uris: vec![uri.into()],
    };
    let mut owner_watcher = s.watcher(alice.clone(), &w);
    let mut watcher = s.watcher(bob.clone(), &w);
    let mut d2: sparkles::stored::Definition = serde_json::from_value(json!({
        "query": "PREFIX ex: <http://ex.org/>\nSELECT ?p WHERE { ?p a ex:Person } LIMIT 1",
        "visibility": "private"
    }))
    .unwrap();
    d2.owner = Some("user:alice".into());
    ds.queries
        .put(
            "people",
            d2,
            sparkles::stored::Change::default(),
            sparkles::stored::Viewer::user("user:alice"),
        )
        .unwrap();
    let wait = s.cfg().watch_interval * 3;
    assert_eq!(
        tokio::time::timeout(wait * 10, owner_watcher.next())
            .await
            .expect("the owner is told of a change to the private query"),
        crate::mcp::notify::Change::Updated(uri.into())
    );
    assert!(
        tokio::time::timeout(wait, watcher.next()).await.is_err(),
        "bob was told of a change to alice's private query"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn stored_tools_bind_list_parameters() {
    let s = writable();
    let ds = s.state.get("t").unwrap();
    for (name, def) in [
        (
            "ages",
            json!({
                "query": "PREFIX ex: <http://ex.org/>\nSELECT ?who ?age WHERE { ?who ex:age ?age }",
                "parameters": { "who": { "type": "iri", "list": true } }
            }),
        ),
        (
            "tick",
            json!({
                "kind": "update",
                "query": "PREFIX ex: <http://ex.org/>\nINSERT { ?who ex:ticked true } WHERE { ?who a ex:Person }",
                "parameters": { "who": { "type": "iri", "list": true } }
            }),
        ),
    ] {
        let d: sparkles::stored::Definition = serde_json::from_value(def).unwrap();
        ds.queries
            .put(
                name,
                d,
                sparkles::stored::Change::default(),
                sparkles::stored::Viewer::TRUSTED,
            )
            .unwrap();
    }
    let writer = user("w", vec![grant(Level::Write, None)]);
    // one text with two lists gives two answers
    let ages = |who: &'static str| {
        let s = &s;
        let writer = &writer;
        async move {
            let args = json!({"who": [format!("<http://ex.org/{who}>")]});
            match s
                .call(
                    "t__ages",
                    args.as_object().cloned().unwrap(),
                    call_for(writer.clone()),
                )
                .await
            {
                Ok(Ok(Outcome::Structured(v))) => v.to_string(),
                Ok(Ok(Outcome::Text(t))) => t,
                Ok(Ok(Outcome::Retained(p))) => p.as_str().to_string(),
                Ok(Err(e)) => panic!("{}", e.text()),
                Err(_) => panic!("unknown tool t__ages"),
            }
        }
    };
    let out = ages("alice").await;
    assert!(out.contains("alice") && !out.contains("bob"), "{out}");
    let out = ages("bob").await;
    assert!(out.contains("bob") && !out.contains("alice"), "{out}");
    // an update binds its list too, and an empty list changes nothing
    let before = head(&s, "t");
    run(&s, &writer, "t__tick", json!({"who": []}))
        .await
        .unwrap();
    assert_eq!(head(&s, "t"), before);
    run(
        &s,
        &writer,
        "t__tick",
        json!({"who": ["<http://ex.org/bob>"]}),
    )
    .await
    .unwrap();
    let ticked = |who: &str| {
        let snap = s.state.get("t").unwrap().store.snapshot();
        sparkles::sparql::query(
            snap,
            &format!("ASK {{ <http://ex.org/{who}> <http://ex.org/ticked> true }}"),
            &sparkles::sparql::QueryOptions::default(),
        )
        .unwrap()
        .boolean
    };
    assert!(ticked("bob"), "bob is ticked");
    assert!(!ticked("alice"), "alice is not ticked");
}

fn put_mark(s: &McpServer, extra: Value) {
    let mut j: Value = serde_json::from_str(MARK).unwrap();
    for (k, v) in extra.as_object().unwrap() {
        j[k] = v.clone();
    }
    s.state
        .get("t")
        .unwrap()
        .queries
        .put(
            "mark",
            serde_json::from_value(j).unwrap(),
            sparkles::stored::Change::default(),
            sparkles::stored::Viewer::TRUSTED,
        )
        .unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn preconditions_and_pins_refuse_a_stored_update() {
    let s = writable();
    put_mark(
        &s,
        json!({ "preconditions": [{
            "ask": "PREFIX ex: <http://ex.org/> ASK { FILTER NOT EXISTS { ?item ex:done true } }",
            "message": "the item is already done"
        }] }),
    );
    let writer = user("w", vec![grant(Level::Write, None)]);
    let main0 = head(&s, "t");
    let alice = "<http://ex.org/alice>";
    // the definition is at version 2
    for pin in [json!({"ifVersion": 1}), json!({"ifDigest": "abc"})] {
        let mut args = json!({ "item": alice });
        for (k, v) in pin.as_object().unwrap() {
            args[k] = v.clone();
        }
        let e = run(&s, &writer, "t__mark", args).await.unwrap_err();
        assert_eq!(&*e.code, "precondition-failed", "{}", e.message);
        assert_eq!(head(&s, "t"), main0);
    }
    let out = run(
        &s,
        &writer,
        "t__mark",
        json!({ "item": alice, "ifVersion": 2 }),
    )
    .await
    .unwrap();
    assert_eq!(out["definition"]["version"], 2, "{out}");
    assert_eq!(out["message"], "stored update mark (version 2)", "{out}");
    let e = run(&s, &writer, "t__mark", json!({ "item": alice }))
        .await
        .unwrap_err();
    assert_eq!(&*e.code, "precondition-failed", "{}", e.message);
    assert!(
        e.message.contains("the item is already done"),
        "{}",
        e.message
    );
    let out = run(
        &s,
        &writer,
        "t__mark",
        json!({ "item": alice, "dryRun": true }),
    )
    .await
    .unwrap();
    assert_eq!(out["outcome"], "precondition-failed", "{out}");
    assert_eq!(head(&s, "t"), main0 + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reviewed_stored_update_writes_a_branch() {
    let s = writable();
    put_mark(&s, json!({ "review": true }));
    let writer = user("w", vec![grant(Level::Write, None)]);
    let (main0, dev0) = (head(&s, "t"), dev_head(&s));
    let args = json!({ "item": "<http://ex.org/alice>" });
    let e = run(&s, &writer, "t__mark", args.clone()).await.unwrap_err();
    assert_eq!(&*e.code, "review-required", "{}", e.message);
    let mut on_dev = args.clone();
    on_dev["branch"] = "dev".into();
    run(&s, &writer, "t__mark", on_dev).await.unwrap();
    assert_eq!(head(&s, "t"), main0);
    assert_eq!(dev_head(&s), dev0 + 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stored_update_of_a_reviewed_agent_goes_to_its_queue() {
    let s = writable();
    put_mark(&s, json!({ "review": true }));
    let ds = s.state.get("t").unwrap();
    crate::settings::store_runtime(
        &s.state,
        &ds,
        &crate::settings::MEMORY,
        &json!({ "agents": { "agent-7": { "sparqlUpdates": "review" } } }),
    )
    .unwrap();
    let agent = user("agent-7", vec![grant(Level::Admin, None)]);
    let main0 = head(&s, "t");
    let queue = "proposals.agent-7.updates";
    let args = json!({ "item": "<http://ex.org/alice>" });
    let mut dry = args.clone();
    dry["dryRun"] = true.into();
    let out = run(&s, &agent, "t__mark", dry).await.unwrap();
    assert_eq!(out["reviewBranch"], queue, "{out}");
    assert!(ds.store.branch_info(queue).is_err(), "a preview creates it");
    let out = run(&s, &agent, "t__mark", args).await.unwrap();
    assert_eq!(out["branch"], queue, "{out}");
    assert_eq!(out["reviewRequired"], true, "{out}");
    assert!(ds.store.branch_info(queue).is_ok());
    assert_eq!(head(&s, "t"), main0, "main is untouched");
}

/// Run tool `name` on this thread, whose subscriber sees its audit records.
#[cfg(feature = "auth")]
fn run_here(s: &McpServer, p: &Principal, name: &str, args: Value) -> Result<Outcome, ToolError> {
    let call = call_for(p.clone());
    super::super::tools::Tools {
        server: s,
        call: &call,
    }
    .stored_query(name, args.as_object().cloned().unwrap())
}

// the capture of audit records is part of the `auth` feature
#[cfg(feature = "auth")]
#[test]
fn every_governed_outcome_is_audited_once() {
    // tools run on a blocking thread of the server's runtime
    let rt = tokio::runtime::Runtime::new().unwrap();
    let _entered = rt.enter();
    let s = writable();
    put_mark(&s, json!({ "review": true }));
    let writer = user("w", vec![grant(Level::Write, None)]);
    let alice = "<http://ex.org/alice>";
    let (_, records) = sparkles_http::auth_test_support::capture_audit(|| {
        for (extra, code) in [
            (json!({ "ifVersion": 1 }), "precondition-failed"),
            (json!({ "ifDigest": "abc" }), "precondition-failed"),
            (json!({ "ifVersion": 2 }), "review-required"),
            (json!({ "dryRun": "true" }), "bad-argument"),
        ] {
            let mut args = extra;
            args["item"] = alice.into();
            let Err(e) = run_here(&s, &writer, "t__mark", args) else {
                panic!("{code}: the update ran");
            };
            assert_eq!(&*e.code, code, "{}", e.message);
        }
        // a preview leaves no record
        assert!(
            run_here(
                &s,
                &writer,
                "t__mark",
                json!({ "item": alice, "dryRun": true })
            )
            .is_ok()
        );
        // without the review the same update commits
        put_mark(
            &s,
            json!({ "preconditions": [{ "ask": "ASK { ?item ?p ?o }", "message": "no item" }] }),
        );
        assert!(run_here(&s, &writer, "t__mark", json!({ "item": alice })).is_ok());
    });
    let runs: Vec<&Value> = records
        .iter()
        .map(|r| &r["fields"])
        .filter(|f| f["event"] == "stored_update")
        .collect();
    let codes: Vec<Option<&str>> = runs.iter().map(|f| f["code"].as_str()).collect();
    assert_eq!(
        codes,
        [
            Some("precondition-failed"),
            Some("precondition-failed"),
            Some("review-required"),
            Some("bad-argument"),
            None
        ],
        "{records:?}"
    );
    for f in &runs[..4] {
        assert_eq!(f["result"], "refused", "{f}");
    }
    assert_eq!(runs[4]["result"], "completed");
    assert_eq!(runs[4]["commit"], head(&s, "t"));
    for f in runs {
        assert_eq!(f["branch"], "main", "{f}");
        assert!(!f.to_string().contains("ex.org"), "{f}");
    }
}

const AGES: &str =
    "PREFIX ex: <http://ex.org/>\nSELECT ?p ?age WHERE { ?p a ex:Person ; ex:age ?age }";

fn put_ages(s: &McpServer, view: Option<&str>) {
    let mut metric = json!({
        "aggregate": "sum", "measure": "age", "grain": ["p"], "dimensions": ["p"],
        "status": "approved"
    });
    if let Some(v) = view {
        metric["view"] = v.into();
    }
    s.state
        .get("t")
        .unwrap()
        .queries
        .put(
            "ages",
            serde_json::from_value(json!({ "query": AGES, "metric": metric })).unwrap(),
            sparkles::stored::Change::default(),
            sparkles::stored::Viewer::TRUSTED,
        )
        .unwrap();
}

/// A branch has the view of `main` by the same name, over its own data.
#[tokio::test(flavor = "multi_thread")]
async fn a_metric_on_a_branch_reads_the_view_of_the_branch() {
    let s = writable();
    let main = s.state.get("t").unwrap();
    let mut def = sparkles::incr::ViewDef::table(AGES);
    def.branches = vec!["*".into()];
    main.dataset.views().put("ages", def).unwrap();
    put_ages(&s, Some("ages"));
    let dev = s.state.branch_dataset(&main, "dev").unwrap();
    let insert = "PREFIX ex: <http://ex.org/> INSERT DATA { ex:cy a ex:Person ; ex:age 100 }";
    dev.dataset.update(insert).unwrap();
    // the two heads have the same number, so a commit cannot tell them apart
    main.dataset
        .update("PREFIX ex: <http://ex.org/> INSERT DATA { ex:di a ex:Person ; ex:age 1 }")
        .unwrap();
    for ds in [&main, &dev] {
        ds.dataset
            .views()
            .wait_built("ages", std::time::Duration::from_secs(10))
            .unwrap();
    }
    let reader = user("r", vec![grant(Level::Read, None)]);
    for (args, sum) in [
        (json!({}), "56"),
        (json!({ "branch": "dev" }), "155"),
        (json!({ "branch": "main" }), "56"),
    ] {
        let out = run(&s, &reader, "t__ages", args.clone()).await.unwrap();
        assert_eq!(out["rows"][0]["value"], sum, "{args}: {out}");
        assert_eq!(out["source"], "view", "{args}: {out}");
    }
}

/// RDFS on read needs no materialization, and a run reads the setting of its own branch.
#[tokio::test(flavor = "multi_thread")]
async fn a_metric_reads_rdfs_without_a_materialization() {
    use sparkles::reasoning::rdfs::NewSchema;
    let s = writable();
    put_ages(&s, None);
    let main = s.state.get("t").unwrap();
    let dev = s.state.branch_dataset(&main, "dev").unwrap();
    for ds in [&main, &dev] {
        ds.dataset
            .update(
                "PREFIX ex: <http://ex.org/>
                 PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
                 INSERT DATA { ex:Pilot rdfs:subClassOf ex:Person . ex:cy a ex:Pilot ; ex:age 5 }",
            )
            .unwrap();
        assert!(ds.read_reasoning().is_none());
    }
    let reader = user("r", vec![grant(Level::Read, None)]);
    let schema = || NewSchema::Graph("default".into());
    main.dataset.reasoning().rdfs().set(schema()).unwrap();
    dev.dataset.reasoning().rdfs().reset().unwrap();
    let library = main
        .dataset
        .queries()
        .metric("ages", None, &[], &Default::default(), &Default::default())
        .unwrap();
    assert_eq!(library.json["rows"][0]["value"], "60", "{}", library.json);
    for (args, sum) in [(json!({}), "60"), (json!({ "branch": "dev" }), "55")] {
        let out = run(&s, &reader, "t__ages", args).await.unwrap();
        assert_eq!(out["rows"][0]["value"], sum, "{out}");
    }
    // the setting of main does not decide what the branch reads
    dev.dataset.reasoning().rdfs().set(schema()).unwrap();
    main.dataset.reasoning().rdfs().reset().unwrap();
    for (args, sum) in [(json!({}), "55"), (json!({ "branch": "dev" }), "60")] {
        let out = run(&s, &reader, "t__ages", args).await.unwrap();
        assert_eq!(out["rows"][0]["value"], sum, "{out}");
    }
}

/// `sparql_query` and `explain_query` read the RDFS setting of the branch they name.
#[tokio::test(flavor = "multi_thread")]
async fn the_query_tools_read_the_rdfs_of_the_branch() {
    use sparkles::reasoning::rdfs::NewSchema;
    let s = writable();
    let main = s.state.get("t").unwrap();
    let dev = s.state.branch_dataset(&main, "dev").unwrap();
    for ds in [&main, &dev] {
        ds.dataset
            .update(
                "PREFIX ex: <http://ex.org/>
                 PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
                 INSERT DATA { ex:Pilot rdfs:subClassOf ex:Person . ex:cy a ex:Pilot }",
            )
            .unwrap();
    }
    let reader = user("r", vec![grant(Level::Read, None)]);
    for (on, off, with_rdfs) in [(&main, &dev, "main"), (&dev, &main, "dev")] {
        let schema = NewSchema::Graph("default".into());
        on.dataset.reasoning().rdfs().set(schema).unwrap();
        off.dataset.reasoning().rdfs().reset().unwrap();
        for branch in ["main", "dev"] {
            let inferred = branch == with_rdfs;
            let query = "PREFIX ex: <http://ex.org/> SELECT ?p WHERE { ?p a ex:Person }";
            let args = json!({ "dataset": "t", "branch": branch, "query": query });
            let mut explain = args.clone();
            explain["profile"] = "run".into();
            let out = run(&s, &reader, "explain_query", explain).await.unwrap();
            assert_eq!(out["rows"], if inferred { 3 } else { 2 }, "{branch}: {out}");
            let out = s
                .call(
                    "sparql_query",
                    args.as_object().cloned().unwrap(),
                    call_for(reader.clone()),
                )
                .await;
            let text = match out {
                Ok(Ok(Outcome::Structured(v))) => v.to_string(),
                Ok(Ok(Outcome::Text(t))) => t,
                Ok(Ok(Outcome::Retained(p))) => p.as_str().to_string(),
                Ok(Err(e)) => panic!("{}", e.text()),
                Err(_) => panic!("unknown tool sparql_query"),
            };
            let found = text.contains("ex:cy") || text.contains("ex.org/cy");
            assert_eq!(found, inferred, "{branch}: {text}");
        }
    }
}

/// The limit holds for the whole result, with the name of the branch.
#[tokio::test(flavor = "multi_thread")]
async fn a_metric_keeps_to_the_result_byte_limit() {
    let s = writable();
    put_ages(&s, None);
    let reader = user("r", vec![grant(Level::Read, None)]);
    for (args, branch) in [
        (json!({ "by": ["p"] }), Value::Null),
        (json!({ "by": ["p"], "branch": "dev" }), json!("dev")),
    ] {
        let out = run(&s, &reader, "t__ages", args.clone()).await.unwrap();
        assert_eq!(out["branch"], branch, "{out}");
        let size = out.to_string().len();
        for (limit, fits) in [(size, true), (size - 1, false)] {
            let limited = McpServer::new(
                s.state.clone(),
                McpConfig {
                    max_bytes: limit,
                    ..McpConfig::default()
                },
            );
            match run(&limited, &reader, "t__ages", args.clone()).await {
                Ok(_) => assert!(fits, "{limit} {args}"),
                Err(e) => {
                    assert!(!fits, "{limit} {args}: {}", e.message);
                    assert_eq!(&*e.code, "budget-result-bytes", "{}", e.message);
                }
            }
        }
    }
}

/// A stored GraphQL tool runs the definition that the branch of the call has, with its
/// visibility there, and never the definition of `main` under the schema of the branch.
#[cfg(feature = "graphql")]
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_graphql_tool_runs_the_definition_of_its_branch() {
    let s = writable();
    let main = s.state.get("t").unwrap();
    let dev = s.state.branch_dataset(&main, "dev").unwrap();
    let sdl = "extend schema @rdf(vocab: \"http://ex.org/\")\ntype Person { age: Int }\n";
    for (ds, persisted_only) in [(&main, false), (&dev, true)] {
        let mut config = sparkles_graphql::Config::new(sdl.to_string());
        config.persisted_only = persisted_only;
        ds.graphql
            .put(config, Default::default(), &|_, _, _| true)
            .unwrap();
    }
    let define = |ds: &Dataset, query: &str, visibility: &str, owner: Option<&str>| {
        let mut d = json!({"language": "graphql", "query": query, "visibility": visibility});
        if let Some(o) = owner {
            d["owner"] = o.into();
        }
        let v = sparkles::stored::Viewer::TRUSTED;
        ds.queries
            .put(
                "people",
                serde_json::from_value(d).unwrap(),
                sparkles::stored::Change::default(),
                v.with_owner(owner),
            )
            .unwrap();
    };
    define(
        &main,
        "query($min: Int!) { allPerson(filter: { age: { gt: $min } }) { nodes { age } } }",
        "dataset",
        None,
    );
    let reader = user("r", vec![grant(Level::Read, None)]);
    let call = async |args: Value| -> Result<Value, ToolError> {
        let args = args.as_object().cloned().unwrap();
        match s.call("t__people", args, call_for(reader.clone())).await {
            Ok(Ok(Outcome::Text(t))) => Ok(serde_json::from_str(&t).unwrap()),
            Ok(Ok(_)) => panic!("not text"),
            Ok(Err(e)) => Err(e),
            Err(_) => panic!("unknown tool"),
        }
    };
    let out = call(json!({"min": 0})).await.unwrap();
    assert!(out["data"]["allPerson"]["nodes"].is_array(), "{out}");
    // the branch, whose schema admits stored queries only, has none of this name
    let e = call(json!({"min": 0, "branch": "dev"})).await.unwrap_err();
    assert_eq!((e.status, e.code.as_ref()), (404, "unknown-query"));
    // a private one of the caller is no query that the branch reviewed
    define(
        &dev,
        "{ allPerson { totalCount } }",
        "private",
        reader.identity(),
    );
    let e = call(json!({"branch": "dev"})).await.unwrap_err();
    assert_eq!((e.status, e.code.as_ref()), (403, "graphql-error"), "{e:?}");
    // the definition of the branch runs, with its own variables
    let own = sparkles::stored::Viewer::TRUSTED.with_owner(reader.identity());
    dev.queries.delete("people", None, own).unwrap();
    define(
        &dev,
        "query($n: Int!) { allPerson(first: $n) { totalCount } }",
        "dataset",
        None,
    );
    let out = call(json!({"n": 1, "branch": "dev"})).await.unwrap();
    assert!(out["data"]["allPerson"]["totalCount"].is_u64(), "{out}");
    assert!(out["data"]["allPerson"].get("nodes").is_none(), "{out}");
    assert!(call(json!({"min": 0, "branch": "dev"})).await.is_err());
}

/// A stored GraphQL tool runs on the branch whose definition it resolved, even when
/// another branch takes the name of that branch before the document runs.
#[cfg(feature = "graphql")]
#[tokio::test(flavor = "multi_thread")]
async fn a_stored_graphql_tool_keeps_the_branch_it_resolved() {
    let s = writable();
    let main = s.state.get("t").unwrap();
    let sdl = "extend schema @rdf(vocab: \"http://ex.org/\")\ntype Person { age: Int }\n";
    let define = |ds: &Dataset, query: &str, persisted_only: bool| {
        let mut config = sparkles_graphql::Config::new(sdl.to_string());
        config.persisted_only = persisted_only;
        ds.graphql
            .put(config, Default::default(), &|_, _, _| true)
            .unwrap();
        ds.queries
            .put(
                "people",
                serde_json::from_value(json!({"language": "graphql", "query": query})).unwrap(),
                sparkles::stored::Change::default(),
                sparkles::stored::Viewer::TRUSTED,
            )
            .unwrap();
    };
    let document = "{ allPerson { totalCount } }";
    define(&main, document, false);
    let dev = s.state.branch_dataset(&main, "dev").unwrap();
    define(&dev, document, false);

    let reader = user("r", vec![grant(Level::Read, None)]);
    let listed = s.stored_tool(&reader, "t__people").unwrap();
    let call = call_for(reader.on_branch(Some("dev")));
    let tools = tools::Tools {
        server: &s,
        call: &call,
    };
    let resolved = tools.on_called_branch(&listed).unwrap();
    assert!(Arc::ptr_eq(&resolved.dataset, &dev));

    // another branch takes the name, with other data and a schema that admits stored
    // queries only
    main.store.rename_branch("dev", "old").unwrap();
    main.store
        .create_branch("dev", &Default::default())
        .unwrap();
    let replacement = s.state.branch_dataset(&main, "dev").unwrap();
    assert!(!Arc::ptr_eq(&replacement, &dev));
    load(
        &replacement,
        "@prefix ex: <http://ex.org/> . ex:carol a ex:Person ; ex:age 40 .",
    );
    define(&replacement, "{ allPerson { nodes { age } } }", true);

    let count = |tool: &stored::StoredTool| {
        let Ok(Outcome::Text(t)) = tools.resolved_graphql(tool, Default::default()) else {
            panic!("a response")
        };
        let out: Value = serde_json::from_str(&t).unwrap();
        out["data"]["allPerson"]["totalCount"].clone()
    };
    assert_eq!(count(&resolved), 2, "the branch that defines the document");
    // a new call takes the document and the data of the branch that has the name now
    let now = tools.on_called_branch(&listed).unwrap();
    assert!(Arc::ptr_eq(&now.dataset, &replacement));
    let Ok(Outcome::Text(t)) = tools.stored_graphql(&listed, Default::default()) else {
        panic!("a response")
    };
    let out: Value = serde_json::from_str(&t).unwrap();
    assert_eq!(
        out["data"]["allPerson"]["nodes"].as_array().unwrap().len(),
        3,
        "{out}"
    );
}
