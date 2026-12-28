//! The typed administration methods against fixed replies: the request each one sends and
//! the model it reads.

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::response::Response;
use oxrdf::{Literal, NamedNode, Term, Triple};
use serde_json::{Value, json};
use sparkles_client::admin_types::{
    AutoReasonRequest, BranchCreate, BranchPatch, BranchSettings, CloneRequest, CompactionPolicy,
    ConflictReport, InferenceExplainRequest, InferenceExplainRequestTriple, LinkEntitiesRequest,
    LinkEntitiesRequestMentionsItem, MergeRequest, PickRequest, QueryReasoningSetting,
    QuotaRequest, RdfTerm, RdfsRequest, RdfsStatus, ReasonRequest, RecallRequest,
    ShexReportResultsItemShape, TextConfig, TextStatus, ValidationConfig, ValidationStatus,
    VectorIndexConfig,
};
use sparkles_client::{
    AdminOptions, At, BranchDeleteOptions, ChangesOptions, Client, Error, Graph,
    MergePreviewOptions, PickPreviewOptions, RdfBody, RdfFormat, SettingsOptions, ShexRequest,
    TextSearchOptions, TokenSource, ValidationOptions,
};
use std::collections::VecDeque;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const COMMIT: &str = r#"{"bulk":false,"generation":"g","kind":"update","parent":6,"ref":"commit:7","seq":7,"future":true}"#;
const TASK: &str = r#"{"cancellable":true,"dataset":"ds","id":"t1","kind":"clone","startedAt":"now","state":"queued"}"#;
const BRANCH: &str =
    r#"{"head":7,"id":"b1","name":"topic/one","protected":true,"storage":{},"future":1}"#;
const MERGED: &str = r#"{"changes":{"inserted":2,"deleted":1},"conflicts":{"found":0},"fastForward":false,"merged":true,"source":{},"target":{},"upToDate":false}"#;
const CONFLICT: &str = r#"{"error":"1 conflict","code":"merge-conflict","conflicts":1,"cells":[{"subject":"<urn:a>","predicate":"<urn:p>","ours":["1"],"theirs":["2"]}]}"#;
const HITS: &str = r#"{"commit":7,"dataset":"ds","hits":[{"literal":{"type":"literal","value":"été","xml:lang":"fr"},"s":{"type":"uri","value":"urn:a"},"score":1.5}],"limited":true}"#;
const VECTOR: &str = r#"{"dimension":3,"exactThreshold":1,"generation":"g","hnsw":{},"memory":{"hnswBytes":1,"residency":"heap","segmentBytes":1},"metric":"cosine","name":"v","overlay":{"deletes":0,"indexed":0,"inserts":0,"overBudget":false,"pending":0},"predicate":"urn:v","rows":2,"skipped":{"malformed":0,"wrongDimension":0,"zeroNorm":0},"state":"ready"}"#;
const LINKED: &str = r#"{"commit":7,"dataset":"ds","mentions":[{"candidates":[{}],"text":"Ada","verdict":"exact"}],"prefixes":{},"search":{"text":true,"vector":true}}"#;
const RECALLED: &str = r#"{"citations":[{"graph":"default","id":1}],"commit":7,"conflicts":[],"dataset":"ds","entities":[{"facts":[{"citation":1,"o":"o","p":"p","s":"s"}],"hop":0,"iri":"urn:a","types":[]}],"prefixes":{},"truncated":false}"#;
const REASONED: &str = r#"{"at":"now","auto":{"enabled":true,"source":"dataset"},"commit":7,"commitsSince":0,"head":7,"inferred":18446744073709551615,"profile":"rdfs","stale":false,"warnings":[]}"#;
const EXPLAINED: &str = r#"{"commit":7,"entailed":true,"mode":"why","trees":[]}"#;
const SHACL: &str = r#"{"conforms":false,"results":[{"focusNode":{"type":"uri","value":"urn:a"},"resultPath":{"type":"path","value":"^<urn:p>"},"value":null,"sourceShape":{"type":"bnode","value":"b0"},"sourceConstraintComponent":{"type":"uri","value":"http://www.w3.org/ns/shacl#MinCountConstraintComponent"},"severity":{"type":"uri","value":"http://www.w3.org/ns/shacl#Violation"},"messages":["too few"],"details":[{"focusNode":{"type":"uri","value":"urn:b"},"resultPath":null,"value":{"type":"literal","value":"1"},"sourceShape":{"type":"uri","value":"urn:s"},"sourceConstraintComponent":{"type":"uri","value":"urn:c"},"severity":{"type":"uri","value":"urn:v"},"messages":[]}]}]}"#;
const SHEX: &str = r#"{"conforms":true,"counts":{"conformant":1,"nonconformant":0},"millis":1,"results":[{"node":{"type":"uri","value":"urn:a"},"shape":{"type":"uri","value":"urn:S"},"status":"conformant"}],"warnings":[]}"#;
const GUARD: &str = r#"{"config":{"mode":"reject"},"language":"shacl","status":{"counters":{},"mode":"reject","recentRejections":[],"warnings":[]}}"#;
const SETTINGS: &str = r#"{"dataset":"ds","declared":{},"effective":{"a":1},"etag":"\"e1\"","kind":"index","locked":[],"overridden":[],"overrides":[],"runtime":{},"sources":{},"status":{"valid":true}}"#;
const QUOTA: &str =
    r#"{"dataset":"ds","defaultMaxBytes":0,"maxBytes":1048576,"source":"dataset","usedBytes":12}"#;
const COMPACTION: &str = r#"{"automaticRuns":1,"dataset":"ds","enabled":true,"failures":0,"measures":{"baseQuads":1,"deltaBytes":1,"deltaQuads":1,"generation":"g","idleSeconds":1,"oldestChangeSeconds":null,"threshold":1,"walBytes":1},"own":{},"policy":{"deltaRatio":0.5,"enabled":true,"idleSeconds":1,"maxAgeSeconds":1,"maxDeltaMb":1,"maxDeltaQuads":1,"maxWalMb":1,"minDeltaQuads":1,"minIntervalSeconds":1,"partial":"auto"},"serverEnabled":true,"state":"off"}"#;

#[derive(Debug)]
struct Seen {
    /// `METHOD /path?name=value&…` with the query decoded.
    line: String,
    prefer: Option<String>,
    if_match: Option<String>,
    body: Vec<u8>,
}

impl Seen {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

type Reply = (u16, String);

#[derive(Clone)]
struct Mock {
    replies: Arc<Mutex<VecDeque<Reply>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

impl Mock {
    /// The one request since the last call.
    fn request(&self) -> Seen {
        let mut seen = self.seen.lock().unwrap();
        assert_eq!(seen.len(), 1, "{seen:?}");
        seen.remove(0)
    }

    fn lines(&self) -> Vec<String> {
        self.seen
            .lock()
            .unwrap()
            .drain(..)
            .map(|seen| seen.line)
            .collect()
    }

    fn reply(&self, status: u16, body: impl Into<String>) {
        self.replies
            .lock()
            .unwrap()
            .push_back((status, body.into()));
    }
}

async fn handle(State(mock): State<Mock>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = to_bytes(body, 64 * 1024).await.unwrap().to_vec();
    let url = reqwest::Url::parse(&format!("http://fixture{}", parts.uri)).unwrap();
    let query: Vec<String> = url
        .query_pairs()
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    let mut line = format!("{} {}", parts.method, url.path());
    if !query.is_empty() {
        line = format!("{line}?{}", query.join("&"));
    }
    assert_eq!(parts.headers["accept"], "application/json", "{line}");
    let header = |name: &str| {
        parts
            .headers
            .get(name)
            .map(|value| value.to_str().unwrap().to_owned())
    };
    mock.seen.lock().unwrap().push(Seen {
        prefer: header("prefer"),
        if_match: header("if-match"),
        line,
        body,
    });
    let (status, body) = mock
        .replies
        .lock()
        .unwrap()
        .pop_front()
        .expect("unexpected HTTP request");
    Response::builder()
        .status(status)
        .header("content-type", "application/json")
        .body(Body::from(body))
        .unwrap()
}

async fn start() -> (Client, Mock) {
    let mock = Mock {
        replies: Arc::default(),
        seen: Arc::default(),
    };
    let app = Router::new().fallback(handle).with_state(mock.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (Client::new(base).unwrap(), mock)
}

fn iri(name: &str) -> NamedNode {
    NamedNode::new(name).unwrap()
}

#[tokio::test]
async fn change_feeds_clones_and_branches() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    mock.reply(
        200,
        format!(
            r#"{{"after":6,"commits":[{{"commit":{COMMIT},"complete":true,"added":1,"removed":0,"changes":[]}}],"dataset":"ds","datasetId":"id","head":{COMMIT},"next":7}}"#
        ),
    );
    let feed = ds
        .changes(
            &ChangesOptions::new()
                .after(At::Commit(6))
                .limit(10)
                .wait(Duration::from_millis(1500)),
        )
        .await
        .unwrap();
    assert_eq!((feed.next, feed.commits[0].commit.seq), (7, 7));
    assert_eq!(feed.head.extra["future"], true);
    assert_eq!(
        mock.request().line,
        "GET /api/v1/datasets/ds/change-feed?after=commit:6&limit=10&wait=1.5"
    );

    mock.reply(202, TASK);
    let mut clone = CloneRequest::new("copy");
    clone.at = Some("commit:7".into());
    let task = ds.clone_dataset(&clone, &options).await.unwrap();
    assert_eq!(task.id, "t1");
    let request = mock.request();
    assert_eq!(request.line, "POST /api/v1/datasets/ds/clone");
    assert_eq!(request.json(), json!({"name":"copy","at":"commit:7"}));

    mock.reply(200, BRANCH);
    let mut patch = BranchPatch {
        protected: Some(true),
        ..BranchPatch::default()
    };
    patch.extra.insert("note".into(), Value::Null);
    let branch = ds
        .update_branch("topic/one", &patch, &options)
        .await
        .unwrap();
    assert!(branch.protected);
    let request = mock.request();
    assert_eq!(
        request.line,
        "PATCH /api/v1/datasets/ds/branches/topic%2Fone"
    );
    assert_eq!(request.json(), json!({"protected":true,"note":null}));

    mock.reply(200, r#"{"dataset":"ds","exemptPredicates":["urn:p"]}"#);
    let body = BranchSettings {
        exempt_predicates: Some(vec!["urn:p".into()]),
        ..BranchSettings::default()
    };
    let settings = ds.update_branch_settings(&body, &options).await.unwrap();
    assert_eq!(settings.exempt_predicates.unwrap(), ["urn:p"]);
    let request = mock.request();
    assert_eq!(request.line, "PATCH /api/v1/datasets/ds/branches");
    assert_eq!(request.json(), json!({"exemptPredicates":["urn:p"]}));

    mock.reply(204, "");
    ds.delete_branch_with("old", &BranchDeleteOptions::new().release_holds())
        .await
        .unwrap();
    assert_eq!(
        mock.request().line,
        "DELETE /api/v1/datasets/ds/branches/old?releaseHolds=true"
    );
}

#[tokio::test]
async fn qualified_handles_refuse_owner_operations_before_dispatch() {
    let (client, mock) = start().await;
    let ds = client.dataset("books@review");
    let options = AdminOptions::new();
    let settings = SettingsOptions::new();
    let merge = MergeRequest::new("topic");
    for error in [
        ds.merge(&merge, &options).await.unwrap_err(),
        ds.merge_async(&merge, &options).await.unwrap_err(),
        ds.preview_merge("topic", &MergePreviewOptions::new())
            .await
            .unwrap_err(),
        ds.create_branch(&BranchCreate::new("draft"))
            .await
            .unwrap_err(),
        ds.delete_branch("draft").await.unwrap_err(),
        ds.update_branch("draft", &BranchPatch::default(), &options)
            .await
            .unwrap_err(),
        ds.update_branch_settings(&BranchSettings::default(), &options)
            .await
            .unwrap_err(),
        ds.delete_stored_query("report").await.unwrap_err(),
        ds.clear_quota(&options).await.unwrap_err(),
        ds.put_settings("index", &json!({}), &settings)
            .await
            .unwrap_err(),
        ds.reset_settings("assistant", None, &settings)
            .await
            .unwrap_err(),
        client.delete_dataset("books@review").await.unwrap_err(),
    ] {
        assert!(
            matches!(error, Error::Config(ref message) if message.contains("unqualified dataset")),
            "{error:?}"
        );
    }
    assert!(mock.lines().is_empty());
}

#[tokio::test]
async fn qualified_handles_reconcile_explicit_branch_selectors() {
    let (client, mock) = start().await;
    let ds = client.dataset("books@review");
    let options = AdminOptions::new();
    let pick = PickRequest::default();
    mock.reply(200, MERGED);
    ds.revert("7", Some("review"), &pick, &options)
        .await
        .unwrap();
    assert_eq!(
        mock.request().line,
        "POST /api/v1/datasets/books/revert?branch=review&commit=7"
    );
    mock.reply(200, MERGED);
    ds.cherry_pick("topic", "7", None, &pick, &options)
        .await
        .unwrap();
    assert_eq!(
        mock.request().line,
        "POST /api/v1/datasets/books/cherry-pick?branch=review&commit=7&source=topic"
    );
    mock.reply(200, SETTINGS);
    ds.settings_kind("index", &SettingsOptions::new().branch("review"))
        .await
        .unwrap();
    assert_eq!(
        mock.request().line,
        "GET /api/v1/datasets/books/settings/index?branch=review"
    );

    mock.reply(400, "{}");
    assert!(matches!(
        ds.revert("7", Some("main"), &pick, &options).await,
        Err(Error::Config(_))
    ));
    assert!(matches!(
        ds.settings_kind("index", &SettingsOptions::new().branch("main"))
            .await,
        Err(Error::Config(_))
    ));
    assert!(mock.lines().is_empty());
}

#[tokio::test]
async fn merges_picks_and_reverts() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    mock.reply(200, format!(r#"{{"merge":{MERGED}}}"#));
    let preview = MergePreviewOptions::new()
        .target("main")
        .conflicts("cell")
        .on_conflict("ours")
        .squash(true)
        .exempt("urn:p")
        .exempt("urn:q")
        .limit(5)
        .entailments(false);
    let result = ds.preview_merge("topic", &preview).await.unwrap();
    assert_eq!(result.changes.inserted, Some(2));
    let request = mock.request();
    assert_eq!(request.line, "POST /api/v1/datasets/ds/merge");
    assert_eq!(
        request.json(),
        json!({"source":"topic","target":"main","conflicts":"cell",
        "onConflict":"ours","squash":true,"exempt":["urn:p","urn:q"],"limit":5,
        "entailments":false,"dryRun":true})
    );

    mock.reply(200, MERGED);
    let mut merge = MergeRequest::new("topic");
    merge.message = Some("merge it".into());
    assert!(ds.merge(&merge, &options).await.unwrap().merged);
    let request = mock.request();
    assert_eq!(request.line, "POST /api/v1/datasets/ds/merge");
    assert_eq!(request.prefer, None);
    assert_eq!(
        request.json(),
        json!({"source":"topic","message":"merge it"})
    );

    mock.reply(202, TASK);
    assert_eq!(ds.merge_async(&merge, &options).await.unwrap().id, "t1");
    assert_eq!(mock.request().prefer.as_deref(), Some("respond-async"));

    mock.reply(409, CONFLICT);
    let error = ds.merge(&merge, &options).await.unwrap_err();
    let report = ConflictReport::from_error(&error).unwrap();
    assert_eq!(report.conflicts, Some(1));
    assert_eq!(report.cells.unwrap()[0].theirs.as_ref().unwrap(), &["2"]);
    mock.request();
    mock.reply(409, r#"{"error":"moved","code":"head-moved"}"#);
    let error = ds.merge(&merge, &options).await.unwrap_err();
    assert!(ConflictReport::from_error(&error).is_none());
    mock.request();

    // a write preview has another shape, so nothing is sent
    merge.dry_run = Some(true);
    let error = ds.merge(&merge, &options).await.unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error:?}");

    let preview = PickPreviewOptions::new().on_conflict("theirs").limit(3);
    let pick = PickRequest::default();
    for _ in 0..4 {
        mock.reply(200, MERGED);
    }
    ds.preview_cherry_pick("topic", "commit:7", Some("dev"), &preview)
        .await
        .unwrap();
    ds.cherry_pick("topic", "7", None, &pick, &options)
        .await
        .unwrap();
    ds.preview_revert("7", None, &preview).await.unwrap();
    ds.revert("7", Some("dev"), &pick, &options).await.unwrap();
    let requests = std::mem::take(&mut *mock.seen.lock().unwrap());
    assert_eq!(requests.len(), 4);
    for (index, line) in [
        "POST /api/v1/datasets/ds/cherry-pick?source=topic&commit=commit:7&branch=dev",
        "POST /api/v1/datasets/ds/cherry-pick?commit=7&source=topic",
        "POST /api/v1/datasets/ds/revert?commit=7",
        "POST /api/v1/datasets/ds/revert?commit=7&branch=dev",
    ]
    .iter()
    .enumerate()
    {
        let request = &requests[index];
        assert_eq!(&request.line, line);
        if index % 2 == 0 {
            assert_eq!(
                request.json(),
                json!({"dryRun":true,"onConflict":"theirs","limit":3})
            );
        } else {
            assert_eq!(request.json(), json!({}));
        }
    }
    mock.reply(202, TASK);
    ds.cherry_pick_async("topic", "7", None, &pick, &options)
        .await
        .unwrap();
    let request = mock.request();
    assert_eq!(request.prefer.as_deref(), Some("respond-async"));
    assert_eq!(request.json(), json!({}));
    mock.reply(202, TASK);
    ds.revert_async("7", None, &pick, &options).await.unwrap();
    assert_eq!(mock.request().prefer.as_deref(), Some("respond-async"));
}

#[tokio::test]
async fn search_and_its_indexes() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    mock.reply(200, HITS);
    let search = TextSearchOptions::new()
        .predicate(iri("urn:label"))
        .predicate(iri("urn:alt"))
        .lang("fr")
        .graph(iri("urn:g"))
        .limit(2)
        .highlight(true);
    let hits = ds.text_search("été & more", &search).await.unwrap();
    assert_eq!(hits.hits[0].s.as_str(), Some("urn:a"));
    assert_eq!(hits.hits[0].literal.xml_lang.as_deref(), Some("fr"));
    assert_eq!(
        mock.request().line,
        "GET /api/v1/datasets/ds/search/text?q=été & more&predicate=urn:label&predicate=urn:alt&lang=fr&graph=urn:g&limit=2&highlight=true"
    );

    // entity search is a read, so a bare 503 is retried
    mock.reply(503, "{}");
    mock.reply(200, LINKED);
    let mentions = vec![LinkEntitiesRequestMentionsItem::new("Ada")];
    let linked = ds
        .link_entities(&LinkEntitiesRequest::new(mentions), &options)
        .await
        .unwrap();
    assert_eq!(linked.mentions[0].verdict, "exact");
    assert_eq!(mock.lines(), ["POST /api/v1/datasets/ds/memory/link"; 2]);

    mock.reply(200, RECALLED);
    let recall = RecallRequest {
        query: Some("who".into()),
        ..RecallRequest::default()
    };
    let facts = ds.recall(&recall, &options).await.unwrap();
    assert_eq!(facts.entities[0].iri, "urn:a");
    let request = mock.request();
    assert_eq!(request.line, "POST /api/v1/datasets/ds/memory/recall");
    assert_eq!(request.json(), json!({"query":"who"}));

    mock.reply(200, r#"{"enabled":false}"#);
    let status = ds.text_index(&options).await.unwrap();
    assert!(matches!(status, TextStatus::Alternative1(s) if !s.enabled));
    mock.reply(202, TASK);
    ds.configure_text_index(&TextConfig::default(), &options)
        .await
        .unwrap();
    mock.reply(202, TASK);
    ds.rebuild_text_index(&options).await.unwrap();
    mock.reply(204, "");
    ds.delete_text_index(&options).await.unwrap();
    assert_eq!(
        mock.lines(),
        [
            "GET /api/v1/datasets/ds/indexes/text",
            "PUT /api/v1/datasets/ds/indexes/text",
            "POST /api/v1/datasets/ds/indexes/text/rebuild",
            "DELETE /api/v1/datasets/ds/indexes/text"
        ]
    );

    mock.reply(
        200,
        format!(
            r#"{{"budgetBytes":9,"generation":"g","indexes":[{VECTOR}],"predicates":[],"usedBytes":1}}"#
        ),
    );
    assert_eq!(ds.vector_indexes(&options).await.unwrap().indexes.len(), 1);
    mock.reply(200, VECTOR);
    assert_eq!(ds.vector_index("v", &options).await.unwrap().dimension, 3);
    mock.reply(201, format!(r#"{{"index":{VECTOR},"task":{TASK}}}"#));
    let created = ds
        .put_vector_index("v", &VectorIndexConfig::new("urn:v"), &options)
        .await
        .unwrap();
    assert_eq!((created.index.rows, created.task.id.as_str()), (2, "t1"));
    mock.reply(202, TASK);
    ds.rebuild_vector_index("v", &options).await.unwrap();
    mock.reply(204, "");
    ds.delete_vector_index("v", &options).await.unwrap();
    assert_eq!(
        mock.lines(),
        [
            "GET /api/v1/datasets/ds/indexes/vector",
            "GET /api/v1/datasets/ds/indexes/vector/v",
            "PUT /api/v1/datasets/ds/indexes/vector/v",
            "POST /api/v1/datasets/ds/indexes/vector/v/rebuild",
            "DELETE /api/v1/datasets/ds/indexes/vector/v"
        ]
    );
}

#[tokio::test]
async fn reasoning() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    mock.reply(200, r#"{"reasoning":null,"head":7}"#);
    assert_eq!(ds.reasoning_status(&options).await.unwrap(), None);
    mock.reply(200, REASONED);
    let status = ds.reasoning_status(&options).await.unwrap().unwrap();
    assert_eq!(status.inferred, i128::from(u64::MAX));
    mock.reply(202, TASK);
    let request = ReasonRequest {
        profile: Some("rdfs".into()),
        ..ReasonRequest::default()
    };
    ds.reason(&request, &options).await.unwrap();
    mock.reply(200, r#"{"removed":12}"#);
    assert_eq!(ds.clear_inferences(&options).await.unwrap(), 12);
    mock.reply(200, REASONED);
    let status = ds
        .set_auto_reasoning(&AutoReasonRequest::new(true), &options)
        .await
        .unwrap();
    assert!(status.unwrap().auto.enabled);
    mock.reply(200, r#"{"reasoning":null,"head":7}"#);
    assert_eq!(ds.clear_auto_reasoning(&options).await.unwrap(), None);
    for _ in 0..3 {
        mock.reply(200, r#"{"profile":"rdfs"}"#);
    }
    let setting = ds.query_reasoning(&options).await.unwrap();
    assert_eq!(setting.profile.as_deref(), Some("rdfs"));
    let setting = QueryReasoningSetting {
        profile: Some("rdfs".into()),
        ..QueryReasoningSetting::default()
    };
    ds.set_query_reasoning(&setting, &options).await.unwrap();
    ds.clear_query_reasoning(&options).await.unwrap();
    for _ in 0..3 {
        mock.reply(200, r#"{"enabled":false}"#);
    }
    let rdfs = ds.rdfs(&options).await.unwrap();
    assert!(matches!(rdfs, RdfsStatus::Alternative1(s) if !s.enabled));
    ds.set_rdfs(&RdfsRequest::new("urn:schema"), &options)
        .await
        .unwrap();
    ds.clear_rdfs(&options).await.unwrap();
    assert_eq!(
        mock.lines(),
        [
            "GET /api/v1/datasets/ds/reasoning",
            "GET /api/v1/datasets/ds/reasoning",
            "POST /api/v1/datasets/ds/reasoning",
            "DELETE /api/v1/datasets/ds/reasoning",
            "PUT /api/v1/datasets/ds/settings/reason-auto",
            "DELETE /api/v1/datasets/ds/settings/reason-auto",
            "GET /api/v1/datasets/ds/settings/reason-query",
            "PUT /api/v1/datasets/ds/settings/reason-query",
            "DELETE /api/v1/datasets/ds/settings/reason-query",
            "GET /api/v1/datasets/ds/settings/rdfs",
            "PUT /api/v1/datasets/ds/settings/rdfs",
            "DELETE /api/v1/datasets/ds/settings/rdfs",
        ]
    );

    mock.reply(200, EXPLAINED);
    let object = Term::from(Literal::new_language_tagged_literal("chat", "fr").unwrap());
    let triple =
        InferenceExplainRequestTriple::new(iri("urn:a").into(), iri("urn:p").into(), object.into());
    let explanation = ds
        .explain_inference(&InferenceExplainRequest::new(triple), &options)
        .await
        .unwrap();
    assert!(explanation.entailed);
    let request = mock.request();
    assert_eq!(request.line, "POST /api/v1/datasets/ds/reasoning/explain");
    assert_eq!(
        request.json(),
        json!({"triple": {
            "s": {"type":"uri","value":"urn:a"},
            "p": {"type":"uri","value":"urn:p"},
            "o": {"type":"literal","value":"chat","xml:lang":"fr"}
        }})
    );
}

#[test]
fn rdf_terms_convert_to_the_wire_form() {
    let quoted = Triple::new(iri("urn:a"), iri("urn:p"), Literal::from(1));
    let term = RdfTerm::from(Term::from(quoted));
    assert_eq!(term.as_str(), None);
    assert_eq!(
        serde_json::to_value(&term).unwrap(),
        json!({"type":"triple","value":{
            "subject": {"type":"uri","value":"urn:a"},
            "predicate": {"type":"uri","value":"urn:p"},
            "object": {"type":"literal","value":"1","datatype":"http://www.w3.org/2001/XMLSchema#integer"}
        }})
    );
}

#[tokio::test]
async fn validation() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    mock.reply(200, SHACL);
    let shapes = "<urn:s> a <http://www.w3.org/ns/shacl#NodeShape> .";
    let scope = ValidationOptions::new()
        .graph(Graph::Union)
        .target("urn:a")
        .target("urn:b")
        .reasoning(false)
        .at(At::Commit(7))
        .server_timeout(Duration::from_secs(5));
    let report = ds
        .shacl(RdfBody::bytes(shapes, RdfFormat::Turtle), &scope)
        .await
        .unwrap();
    assert!(!report.conforms);
    let result = &report.results[0];
    assert_eq!(result.result_path.as_ref().unwrap().r#type, "path");
    assert_eq!(result.value, None);
    assert_eq!(result.messages, ["too few"]);
    assert_eq!(result.details[0].focus_node.as_str(), Some("urn:b"));
    let request = mock.request();
    assert_eq!(
        request.line,
        "POST /api/v1/datasets/ds/validation/shacl?format=json&graph=union&reasoning=false&at=commit:7&timeout=5&target=urn:a&target=urn:b"
    );
    assert_eq!(request.body, shapes.as_bytes());

    let n3 = RdfBody::bytes(shapes, RdfFormat::N3);
    let error = ds.shacl(n3, &ValidationOptions::new()).await.unwrap_err();
    assert!(
        matches!(&error, Error::Config(message) if message.contains("text/n3")),
        "{error:?}"
    );

    mock.reply(200, r#"{"conforms":true,"results":[]}"#);
    let report = ds
        .shacl_stored("guard", &ValidationOptions::new())
        .await
        .unwrap();
    assert!(report.conforms);
    let request = mock.request();
    assert_eq!(
        request.line,
        "POST /api/v1/datasets/ds/validation/shacl?format=json&shapes=guard"
    );
    assert!(request.body.is_empty());

    mock.reply(200, SHEX);
    let shex = ShexRequest::new("<urn:S> {}", "<urn:a>@<urn:S>");
    let report = ds.shex(&shex, &ValidationOptions::new()).await.unwrap();
    assert_eq!(report.results[0].status, "conformant");
    assert!(matches!(
        &report.results[0].shape,
        ShexReportResultsItemShape::Alternative1(shape) if shape.as_str() == Some("urn:S")
    ));
    let request = mock.request();
    assert_eq!(
        request.line,
        "POST /api/v1/datasets/ds/validation/shex?format=json"
    );
    assert_eq!(
        request.json(),
        json!({"schema":"<urn:S> {}","map":"<urn:a>@<urn:S>"})
    );
    mock.reply(200, SHEX);
    ds.shex_guard("<urn:a>@START", &ValidationOptions::new())
        .await
        .unwrap();
    assert_eq!(
        mock.request().line,
        "POST /api/v1/datasets/ds/validation/shex?format=json&schema=guard&map=<urn:a>@START"
    );
    mock.reply(
        200,
        SHEX.replace(r#"{"type":"uri","value":"urn:S"}"#, r#"{"type":"start"}"#),
    );
    let report = ds.shex(&shex, &ValidationOptions::new()).await.unwrap();
    assert!(matches!(
        &report.results[0].shape,
        ShexReportResultsItemShape::Alternative2(start) if start.r#type == "start"
    ));
    mock.request();
    let error = ds.shex(&shex, &scope).await.unwrap_err();
    assert!(matches!(error, Error::Config(_)), "{error:?}");

    mock.reply(200, r#"{"config":null}"#);
    let status = ds.write_validation(&options).await.unwrap();
    assert!(matches!(status, ValidationStatus::Alternative1(_)));
    mock.reply(200, GUARD);
    let status = ds
        .set_write_validation(&ValidationConfig::new("reject").into(), &options)
        .await
        .unwrap();
    assert!(matches!(status, ValidationStatus::Alternative3(_)));
    mock.reply(204, "");
    ds.clear_write_validation(&options).await.unwrap();
    assert_eq!(
        mock.lines(),
        [
            "GET /api/v1/datasets/ds/settings/validation",
            "PUT /api/v1/datasets/ds/settings/validation",
            "DELETE /api/v1/datasets/ds/settings/validation"
        ]
    );
}

struct Rotating(Arc<Mutex<Vec<bool>>>);

impl TokenSource for Rotating {
    fn token(
        &self,
        refresh: bool,
    ) -> Pin<Box<dyn Future<Output = sparkles_client::Result<String>> + Send + '_>> {
        self.0.lock().unwrap().push(refresh);
        Box::pin(async { Ok("token".to_owned()) })
    }
}

#[tokio::test]
async fn a_401_is_not_retried_without_leave() {
    const EXPIRED: &str = r#"{"error":"expired"}"#;
    let (client, mock) = start().await;
    let asked = Arc::new(Mutex::new(Vec::new()));
    let base = client.base_url().unwrap().as_str();
    let client = Client::builder(base)
        .token_source(Rotating(asked.clone()))
        .build()
        .unwrap();
    let ds = client.dataset("ds");
    let shapes = b"<urn:s> <urn:p> 1 .".as_slice();

    // a reader is consumed by the first request
    mock.reply(401, EXPIRED);
    let body = RdfBody::reader(shapes, RdfFormat::Turtle);
    let error = ds.shacl(body, &ValidationOptions::new()).await.unwrap_err();
    assert_eq!(error.status(), Some(401));
    mock.request();

    mock.reply(401, EXPIRED);
    let options = AdminOptions::new().no_retry();
    let error = ds.quota(&options).await.unwrap_err();
    assert_eq!(error.status(), Some(401));
    mock.request();
    assert_eq!(*asked.lock().unwrap(), [false, false]);

    // a replayable read still refreshes
    mock.reply(401, EXPIRED);
    mock.reply(200, QUOTA);
    ds.quota(&AdminOptions::new()).await.unwrap();
    assert_eq!(mock.lines().len(), 2);
    assert_eq!(*asked.lock().unwrap(), [false, false, false, true]);
}

#[tokio::test]
async fn settings_quotas_and_compaction() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = AdminOptions::new();

    mock.reply(
        200,
        format!(r#"{{"dataset":"ds","kinds":{{"index":{SETTINGS}}}}}"#),
    );
    let all = ds.settings(&options).await.unwrap();
    assert_eq!(all.kinds["index"].effective["a"], 1);
    mock.request();

    let matching = SettingsOptions::new().branch("dev").if_match("\"e1\"");
    mock.reply(200, SETTINGS);
    let kind = ds.settings_kind("index", &matching).await.unwrap();
    assert_eq!(kind.etag, "\"e1\"");
    let request = mock.request();
    assert_eq!(
        request.line,
        "GET /api/v1/datasets/ds/settings/index?branch=dev"
    );
    assert_eq!(request.if_match, None);
    mock.reply(200, SETTINGS);
    ds.put_settings("index", &json!({"a":1}), &matching)
        .await
        .unwrap();
    let request = mock.request();
    assert_eq!(
        request.line,
        "PUT /api/v1/datasets/ds/settings/index?branch=dev"
    );
    assert_eq!(request.if_match.as_deref(), Some("\"e1\""));
    mock.reply(200, SETTINGS);
    ds.patch_settings("index", &json!({"a":null}), &SettingsOptions::new())
        .await
        .unwrap();
    let request = mock.request();
    assert_eq!(request.line, "PATCH /api/v1/datasets/ds/settings/index");
    assert_eq!(request.json(), json!({"a":null}));
    mock.reply(200, SETTINGS);
    ds.reset_settings("index", Some("a"), &SettingsOptions::new())
        .await
        .unwrap();
    assert_eq!(
        mock.request().line,
        "DELETE /api/v1/datasets/ds/settings/index?field=a"
    );

    for _ in 0..3 {
        mock.reply(200, QUOTA);
    }
    assert_eq!(ds.quota(&options).await.unwrap().used_bytes, 12);
    let quota = QuotaRequest {
        max_mb: Some(1),
        ..QuotaRequest::default()
    };
    ds.set_quota(&quota, &options).await.unwrap();
    ds.clear_quota(&options).await.unwrap();
    for _ in 0..3 {
        mock.reply(200, COMPACTION);
    }
    assert!(ds.compaction(&options).await.unwrap().enabled);
    let policy = CompactionPolicy {
        delta_ratio: Some(0.5),
        ..CompactionPolicy::default()
    };
    ds.set_compaction(&policy, &options).await.unwrap();
    ds.clear_compaction(&options).await.unwrap();
    assert_eq!(
        mock.lines(),
        [
            "GET /api/v1/datasets/ds/settings/quota",
            "PUT /api/v1/datasets/ds/settings/quota",
            "DELETE /api/v1/datasets/ds/settings/quota",
            "GET /api/v1/datasets/ds/settings/compaction",
            "PUT /api/v1/datasets/ds/settings/compaction",
            "DELETE /api/v1/datasets/ds/settings/compaction"
        ]
    );
}

#[cfg(feature = "blocking")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_blocking_methods_mirror_the_async_ones() {
    let (client, mock) = start().await;
    mock.reply(200, MERGED);
    mock.reply(204, "");
    tokio::task::spawn_blocking(move || {
        let ds = sparkles_client::blocking::Client::from_async(client)
            .unwrap()
            .dataset("ds");
        let options = AdminOptions::new();
        assert!(
            ds.merge(&MergeRequest::new("dev"), &options)
                .unwrap()
                .merged
        );
        ds.delete_text_index(&options).unwrap();
    })
    .await
    .unwrap();
    assert_eq!(
        mock.lines(),
        [
            "POST /api/v1/datasets/ds/merge",
            "DELETE /api/v1/datasets/ds/indexes/text"
        ]
    );
}

#[tokio::test]
async fn layered_settings_reject_other_kinds_before_dispatch() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = SettingsOptions::new();
    for kind in ["quota", "validation", "compaction", "unknown"] {
        mock.reply(200, SETTINGS);
        assert!(matches!(
            ds.put_settings(kind, &json!({}), &options).await,
            Err(Error::Config(_))
        ));
        assert!(matches!(
            ds.patch_settings(kind, &json!({}), &options).await,
            Err(Error::Config(_))
        ));
        assert!(matches!(
            ds.settings_kind(kind, &options).await,
            Err(Error::Config(_))
        ));
        for field in [None, Some("maxBytes")] {
            assert!(matches!(
                ds.reset_settings(kind, field, &options).await,
                Err(Error::Config(_))
            ));
        }
    }
    assert!(mock.lines().is_empty());
}

#[tokio::test]
async fn merge_previews_keep_the_candidate_report_and_direct_results() {
    let (client, mock) = start().await;
    let ds = client.dataset("ds");
    let options = MergePreviewOptions::new().entailments(true);
    let mut merge: Value = serde_json::from_str(MERGED).unwrap();
    merge["merged"] = json!(false);
    let report = json!({
        "merge": merge, "dryRun": true, "committed": false, "wouldCommit": true,
        "outcome": "commit", "storage": {"allowed": true}, "head": 8,
        "commit": {"seq": 9}, "changes": {"sample": []},
        "entailments": {
            "entailmentDiffFormat": 1, "added": 3, "removed": 0, "byClass": {}, "byPredicate": {},
            "from": {"selector": "before", "commit": 8}, "to": {"selector": "after", "commit": 9},
            "sample": {"added": [], "removed": []}, "sampleTruncated": true,
            "findingsComplete": true, "newFindings": [], "warnings": []
        }
    });
    mock.reply(200, report.to_string());
    let result = ds.preview_merge("topic", &options).await.unwrap();
    assert_eq!(result.preview_outcome.as_deref(), Some("commit"));
    assert_eq!(result.entailments.as_ref().unwrap().added, 3);
    assert_eq!(result.extra["storage"]["allowed"], true);
    assert_eq!(result.extra["head"], 8);
    assert_eq!(result.extra["previewCommit"]["seq"], 9);
    assert_eq!(result.extra["previewChanges"]["sample"], json!([]));
    assert_eq!(result.changes.inserted, Some(2));
    assert!(result.commit.is_none());
    assert_eq!(
        serde_json::to_value(&result).unwrap()["changes"]["inserted"],
        2
    );
    assert_eq!(mock.request().json()["entailments"], true);

    mock.reply(
        200,
        json!({
            "merge": merge, "outcome": "rejected", "wouldCommit": false,
            "validation": {"conforms": false}, "storage": {"allowed": true},
            "code": "validation-failed", "error": "validation failed"
        })
        .to_string(),
    );
    let result = ds
        .preview_revert("7", None, &PickPreviewOptions::new())
        .await
        .unwrap();
    assert_eq!(result.preview_outcome.as_deref(), Some("rejected"));
    assert_eq!(result.extra["validation"]["conforms"], false);
    assert_eq!(result.extra["wouldCommit"], false);
    assert_eq!(result.extra["code"], "validation-failed");

    mock.reply(
        200,
        json!({
            "merge": merge, "outcome": "storage-refused", "storage": {"allowed": false},
            "entailments": null, "entailmentsUnavailable": "no candidate"
        })
        .to_string(),
    );
    let result = ds.preview_merge("topic", &options).await.unwrap();
    assert_eq!(result.preview_outcome.as_deref(), Some("storage-refused"));
    assert!(result.entailments.is_none());
    assert_eq!(
        result.entailments_unavailable.as_deref(),
        Some("no candidate")
    );
    assert_eq!(result.extra["storage"]["allowed"], false);

    merge["upToDate"] = json!(true);
    merge["entailmentsUnavailable"] = json!("unchanged");
    mock.reply(200, merge.to_string());
    let result = ds.preview_merge("topic", &options).await.unwrap();
    assert!(result.up_to_date);
    assert_eq!(result.entailments_unavailable.as_deref(), Some("unchanged"));
}
