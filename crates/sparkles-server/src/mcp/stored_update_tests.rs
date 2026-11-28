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
fn writable() -> McpServer {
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

fn user(name: &str, grants: Vec<Restricted>) -> Principal {
    let access = Access::of(Grants {
        restricted: grants,
        ..Default::default()
    });
    Principal::new(PrincipalKind::User, name, Scheme::Basic, access)
}

fn grant(level: Level, branches: Option<Vec<String>>) -> Restricted {
    Restricted {
        dataset: "t".into(),
        level,
        graphs: None,
        endpoints: None,
        lifts: Vec::new(),
        branches,
        server_models: false,
    }
}

fn call_for(principal: Principal) -> Call {
    Call {
        arrived: Instant::now(),
        cancel: Arc::new(AtomicBool::new(false)),
        request_id: "stored-update-test".into(),
        principal,
        headers: None,
        held: None,
        grant: None,
        preparation: None,
    }
}

async fn run(s: &McpServer, p: &Principal, tool: &str, args: Value) -> Result<Value, ToolError> {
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
    d.owner = Some("alice".into());
    ds.queries
        .put(
            "people",
            d,
            sparkles::stored::Change::default(),
            sparkles::stored::Viewer::user("alice"),
        )
        .unwrap();
    let alice = user("alice", vec![grant(Level::Read, None)]);
    let bob = user("bob", vec![grant(Level::Read, None)]);
    let admin = user("root", vec![grant(Level::Admin, None)]);
    assert!(s.stored_tool(&alice, "t__people").is_some());
    assert!(s.stored_tool(&bob, "t__people").is_none());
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

    // a subscription to the resource of another owner's query sees no change
    let w = crate::mcp::notify::Watch {
        tools: false,
        resources: false,
        uris: vec!["sparkles://datasets/t/queries/people".into()],
    };
    let mut watcher = s.watcher(bob.clone(), &w);
    let mut d2: sparkles::stored::Definition = serde_json::from_value(json!({
        "query": "PREFIX ex: <http://ex.org/>\nSELECT ?p WHERE { ?p a ex:Person } LIMIT 1",
        "visibility": "private"
    }))
    .unwrap();
    d2.owner = Some("alice".into());
    ds.queries
        .put(
            "people",
            d2,
            sparkles::stored::Change::default(),
            sparkles::stored::Viewer::user("alice"),
        )
        .unwrap();
    let wait = s.cfg().watch_interval * 3;
    assert!(
        tokio::time::timeout(wait, watcher.next()).await.is_err(),
        "bob was told of a change to alice's private query"
    );
}
