//! Flagship Demo 2.1 (Agent Memory & Reviewed Ontology Evolution, item 462) live
//! cross-surface integration tests over the checked-in `testsuite/memory/agent-memory/`
//! fixture pack and C33 platform controls (approval queue, branch handoff, MCP data-change
//! resources, HTTP/MCP parity, role-scoped hidden-vs-missing equivalence, and append-only
//! ontology migration rollback).

use super::*;
use crate::auth::{Access, Identity, Kind as AuthKind, Principal, Scheme};
use crate::http::router_tests::auth::hash_password_with;
use crate::http::router_tests::auth::{AuthServer, Fixture, b, build, call};
use crate::mcp::notify::{Change, Watch};
use crate::mcp::{McpConfig, McpServer};
use std::collections::BTreeSet;
use std::time::Duration;

const MANIFEST_JSON: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/manifest.json");
const REPLAY_JSON: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/data/replay-fixture.json");
const V1_ONTOLOGY: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/ontology/v1/ops-memory.ttl");
const V1_SHAPES: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/ontology/v1/shapes.ttl");
const V2_ONTOLOGY: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/ontology/v2/ops-memory.ttl");
const V2_SHAPES: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/ontology/v2/shapes.ttl");
const ENTITIES_TTL: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/data/entities.ttl");
const CLAIMS_TRIG: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/data/claims-dataset.trig");
const FAILING_CANDIDATE: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/migration/failing-candidate.ttl");
const REMEDIATION_PATCH: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/migration/remediation-patch.ttl");
const HANDOVER_TEXT: &str =
    include_str!("../../../../../testsuite/memory/agent-memory/data/sources/handover-2026-01.txt");
const RUNBOOK_JSON: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/data/sources/runbook-audit-2026-03.json"
);
const Q01: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/queries/Q01-memory-accepted-retrieval.rq"
);
const Q02: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/queries/Q02-temporal-point-in-time.rq"
);
const Q03: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/queries/Q03-temporal-interval-overlap.rq"
);
const Q04: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/queries/Q04-citation-and-lineage-accuracy.rq"
);
const Q05: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/queries/Q05-conflict-and-lifecycle-audit.rq"
);
const Q06: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/queries/Q06-auth-hidden-vs-missing.rq"
);
const EXP_Q01: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/expected/Q01-memory-accepted-retrieval.json"
);
const EXP_Q04: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/expected/Q04-citation-and-lineage-accuracy.json"
);
const EXP_Q05: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/expected/Q05-conflict-and-lifecycle-audit.json"
);
const EXP_Q06: &str = include_str!(
    "../../../../../testsuite/memory/agent-memory/expected/Q06-auth-hidden-vs-missing.json"
);

const DS: &str = "ops-memory-demo";
const G_ONTOLOGY: &str = "urn:x-sparkles:demo:agent-memory:graph:ontology";
const G_SHAPES: &str = "urn:x-sparkles:demo:agent-memory:graph:shapes";
const G_ENTITIES: &str = "urn:x-sparkles:demo:agent-memory:graph:entities";
const G_SOURCES_PUB: &str = "urn:x-sparkles:demo:agent-memory:graph:sources-public";
const G_PROPOSALS_PUB: &str = "urn:x-sparkles:demo:agent-memory:graph:proposals-public";
const G_DECISIONS: &str = "urn:x-sparkles:demo:agent-memory:graph:decisions";
const G_SUPPORTS: &str = "urn:x-sparkles:demo:agent-memory:graph:supports";
const G_ACCEPTED: &str = "urn:x-sparkles:demo:agent-memory:graph:accepted";
const G_SOURCES_RES: &str = "urn:x-sparkles:demo:agent-memory:graph:sources-restricted";
const G_PROPOSALS_RES: &str = "urn:x-sparkles:demo:agent-memory:graph:proposals-restricted";
const G_DECISIONS_RES: &str = "urn:x-sparkles:demo:agent-memory:graph:decisions-restricted";
const G_SUPPORTS_RES: &str = "urn:x-sparkles:demo:agent-memory:graph:supports-restricted";
const G_ACCEPTED_RES: &str = "urn:x-sparkles:demo:agent-memory:graph:accepted-restricted";

const EVIDENCE_GRAPHS: [&str; 10] = [
    G_SOURCES_PUB,
    G_PROPOSALS_PUB,
    G_SOURCES_RES,
    G_PROPOSALS_RES,
    G_DECISIONS,
    G_SUPPORTS,
    G_ACCEPTED,
    G_DECISIONS_RES,
    G_SUPPORTS_RES,
    G_ACCEPTED_RES,
];

fn pct_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn demo_server(mcp_flags: Vec<&'static str>) -> AuthServer {
    let hash = |u: &str| hash_password_with(&format!("{u}-pw"), 8, 1, 1).unwrap();
    let s = build(Fixture {
        mcp: Some(mcp_flags),
        extra: format!(
            r#"
[[users]]
name = "reviewer-claire"
password = "{claire}"
datasets = {{ "ops-memory-demo" = "admin", "ops-memory-static" = "admin" }}

[[users]]
name = "agent-ingester"
password = "{ingester}"
datasets = {{ "ops-memory-demo" = "write" }}

[[users]]
name = "security-reviewer"
password = "{security}"
[[users.grants]]
dataset = "ops-memory-demo"
level = "write"
graphs = [
  "{G_ONTOLOGY}", "{G_SHAPES}", "{G_ENTITIES}",
  "{G_SOURCES_PUB}", "{G_PROPOSALS_PUB}", "{G_DECISIONS}", "{G_SUPPORTS}", "{G_ACCEPTED}",
  "{G_SOURCES_RES}", "{G_PROPOSALS_RES}", "{G_DECISIONS_RES}", "{G_SUPPORTS_RES}", "{G_ACCEPTED_RES}"
]
[[users.grants]]
dataset = "ops-memory-static"
level = "read"
graphs = [
  "{G_SOURCES_PUB}", "{G_PROPOSALS_PUB}", "{G_DECISIONS}", "{G_SUPPORTS}", "{G_ACCEPTED}",
  "{G_SOURCES_RES}", "{G_PROPOSALS_RES}", "{G_DECISIONS_RES}", "{G_SUPPORTS_RES}", "{G_ACCEPTED_RES}"
]

[[users]]
name = "public-agent"
password = "{public}"
[[users.grants]]
dataset = "ops-memory-demo"
level = "read"
graphs = [
  "{G_ONTOLOGY}", "{G_SHAPES}", "{G_ENTITIES}",
  "{G_SOURCES_PUB}", "{G_PROPOSALS_PUB}", "{G_DECISIONS}", "{G_SUPPORTS}", "{G_ACCEPTED}"
]
[[users.grants]]
dataset = "ops-memory-static"
level = "read"
graphs = [
  "{G_SOURCES_PUB}", "{G_PROPOSALS_PUB}", "{G_DECISIONS}", "{G_SUPPORTS}", "{G_ACCEPTED}"
]
"#,
            claire = hash("reviewer-claire"),
            ingester = hash("agent-ingester"),
            security = hash("security-reviewer"),
            public = hash("public-agent"),
        ),
        ..Default::default()
    });
    let ds = s.state.attach(DS, DbType::Persistent, None).unwrap();
    for (graph, ttl) in [
        (G_ONTOLOGY, V1_ONTOLOGY),
        (G_SHAPES, V1_SHAPES),
        (G_ENTITIES, ENTITIES_TTL),
    ] {
        ds.store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                oxrdfio::RdfFormat::Turtle,
                Some(oxrdf::NamedNode::new(graph).unwrap()),
            )])
            .unwrap();
    }
    s
}

fn head(s: &AuthServer, ds: &str) -> u64 {
    s.state.get(ds).unwrap().store.head_commit().seq
}

async fn mcp_call(s: &AuthServer, user: &str, name: &str, mut args: J) -> J {
    if !args.as_object().unwrap().contains_key("dataset") {
        args["dataset"] = json!(DS);
    }
    tool(&s.app, name, args, &[("authorization", &b(user))]).await
}

async fn mcp_ok(s: &AuthServer, user: &str, name: &str, args: J) -> J {
    let r = mcp_call(s, user, name, args).await;
    assert_eq!(r["isError"], false, "{name} as {user}: {r}");
    r["structuredContent"].clone()
}

async fn http_json(
    s: &AuthServer,
    method: &str,
    path: &str,
    user: &str,
    body: Option<&J>,
) -> crate::http::router_tests::auth::R {
    let payload = body.map(ToString::to_string).unwrap_or_default();
    let mut headers = vec![("authorization", b(user))];
    if body.is_some() {
        headers.push(("content-type", "application/json".into()));
    }
    let refs: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    call(&s.app, method, path, &refs, &payload).await
}

async fn http_sparql(s: &AuthServer, ds: &str, user: &str, query: &str, at: Option<&str>) -> J {
    let path = match at {
        Some(sel) => format!("/{ds}/sparql?at={}", pct_encode(sel)),
        None => format!("/{ds}/sparql"),
    };
    let r = call(
        &s.app,
        "POST",
        &path,
        &[
            ("authorization", &b(user)),
            ("content-type", "application/sparql-query"),
            ("accept", "application/sparql-results+json"),
        ],
        query,
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.text());
    r.json()
}

fn record_by_key<'a>(resp: &'a J, key: &str) -> &'a J {
    resp["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["key"] == key)
        .unwrap_or_else(|| panic!("record key {key} missing from {resp}"))
}

async fn configure_evidence_from_manifest(s: &AuthServer) {
    let manifest: J = serde_json::from_str(MANIFEST_JSON).unwrap();
    let settings = &manifest["evidenceSettings"];
    // Non-admin must be refused with 403.
    let denied = http_json(
        s,
        "PUT",
        &format!("/api/v1/datasets/{DS}/settings/evidence"),
        "agent-ingester",
        Some(settings),
    )
    .await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.text());

    let ok = http_json(
        s,
        "PUT",
        &format!("/api/v1/datasets/{DS}/settings/evidence"),
        "reviewer-claire",
        Some(settings),
    )
    .await;
    assert_eq!(ok.status, StatusCode::OK, "{}", ok.text());
}

fn graph_quads_snapshot(s: &AuthServer, graph: &str) -> BTreeSet<String> {
    let ds = s.state.get(DS).unwrap();
    let q = format!("SELECT ?s ?p ?o WHERE {{ GRAPH <{graph}> {{ ?s ?p ?o }} }}");
    sparkles::sparql::query(ds.store.snapshot(), &q, &Default::default())
        .unwrap()
        .rows()
        .unwrap()
        .into_iter()
        .map(|r| {
            r.values()
                .iter()
                .map(|v| v.as_ref().map_or_else(String::new, ToString::to_string))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn demo21_v1_evidence_lifecycle_and_http_mcp_parity() {
    let s = demo_server(vec!["--mcp-allow-update"]);
    let replay: J = serde_json::from_str(REPLAY_JSON).unwrap();

    // 1. Validate v1 entities against v1 SHACL shapes via MCP.
    let shacl_v1 = mcp_ok(
        &s,
        "reviewer-claire",
        "validate_shacl",
        json!({"shapes": V1_SHAPES, "graph": G_ENTITIES}),
    )
    .await;
    assert_eq!(shacl_v1["conforms"], true, "{shacl_v1}");

    // 2. Apply C25 evidence settings from manifest.json.
    configure_evidence_from_manifest(&s).await;

    // 3. Direct-write refusal (`409 profile-managed-graph`) over BOTH HTTP and MCP.
    let direct_update = format!(
        "INSERT DATA {{ GRAPH <{G_ACCEPTED}> {{ <urn:x-sparkles:demo:agent-memory:data:svc-ledger> <urn:x-sparkles:demo:agent-memory:vocab#ownedBy> <urn:x-sparkles:demo:agent-memory:data:team-platform> }} }}"
    );
    let http_direct = call(
        &s.app,
        "POST",
        &format!("/{DS}/update"),
        &[
            ("authorization", &b("reviewer-claire")),
            ("content-type", "application/sparql-update"),
        ],
        &direct_update,
    )
    .await;
    assert_eq!(
        http_direct.status,
        StatusCode::CONFLICT,
        "{}",
        http_direct.text()
    );
    assert_eq!(
        http_direct.json()["code"],
        "profile-managed-graph",
        "{}",
        http_direct.text()
    );

    let mcp_direct = mcp_call(
        &s,
        "reviewer-claire",
        "sparql_update",
        json!({"update": direct_update}),
    )
    .await;
    assert_eq!(mcp_direct["isError"], true, "{mcp_direct}");
    assert_eq!(tool_error(&mcp_direct), "profile-managed-graph");

    // 4. `propose-and-replay` from replay-fixture.json: HTTP commit, MCP exact replay,
    //    and HTTP divergent payload 409 idempotency-conflict without advancing head.
    let propose_scenario = replay["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "propose-and-replay")
        .unwrap();
    let req = &propose_scenario["request"];
    let div_req = &propose_scenario["divergentPayloadRequest"];

    let first_r = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims"),
        "agent-ingester",
        Some(req),
    )
    .await;
    assert_eq!(first_r.status, StatusCode::OK, "{}", first_r.text());
    let first = first_r.json();
    assert_eq!(first["committed"], true, "{first}");
    assert_eq!(first["replayed"], false, "{first}");
    assert!(first.get("changed").is_none(), "{first}");

    // Exact replay over MCP `propose_claims` returns identical operation, commit, and records.
    let mcp_replay = mcp_ok(&s, "agent-ingester", "propose_claims", req.clone()).await;
    assert_eq!(mcp_replay["committed"], false, "{mcp_replay}");
    assert_eq!(mcp_replay["replayed"], true, "{mcp_replay}");
    assert!(mcp_replay.get("changed").is_none(), "{mcp_replay}");
    for field in [
        "operation",
        "commit",
        "branchId",
        "firstAvailableAt",
        "hold",
    ] {
        assert_eq!(mcp_replay[field], first[field], "field {field} drifted");
    }

    let head_before_div = head(&s, DS);
    let div_r = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims"),
        "agent-ingester",
        Some(div_req),
    )
    .await;
    assert_eq!(div_r.status, StatusCode::CONFLICT, "{}", div_r.text());
    assert_eq!(div_r.json()["code"], "idempotency-conflict");
    assert_eq!(head(&s, DS), head_before_div);

    // 5. Unicode code-point passage citation (`Zürich` shifts code-point offset 32 away
    //    from UTF-8 byte offset 33) + RFC 6901 JSON Pointer (`~1` and `~0`) + 422 span-mismatch.
    let char_start: usize = HANDOVER_TEXT
        .char_indices()
        .enumerate()
        .find(|(_, (byte_idx, _))| HANDOVER_TEXT[*byte_idx..].starts_with("ledger-svc"))
        .map(|(ci, _)| ci)
        .unwrap();
    assert_eq!(char_start, 32, "Zürich must shift code-point start to 32");
    let quote = "ledger-svc is owned by Platform Core for Q1 2026";
    let char_end = char_start + quote.chars().count();
    let ctrl = sparkles::task::Control::none();
    let quote_digest = sparkles::evidence::Sha256Digest::of_bytes(quote.as_bytes(), &ctrl)
        .unwrap()
        .to_string();
    let runbook_ptr = "/services/ledger~1core/runbook";
    let retention_ptr = "/services/ledger~1core/retention~0days";
    let runbook_val_digest =
        sparkles::evidence::Sha256Digest::of_bytes(b"\"rb-ledger-failover\"", &ctrl)
            .unwrap()
            .to_string();
    let retention_val_digest = sparkles::evidence::Sha256Digest::of_bytes(b"365", &ctrl)
        .unwrap()
        .to_string();
    let bad_span = mcp_call(
        &s,
        "agent-ingester",
        "propose_claims",
        json!({
            "sourceGraph": G_SOURCES_PUB,
            "proposalGraph": G_PROPOSALS_PUB,
            "revisions": [{
                "key": "rev-bad",
                "source": "urn:x-sparkles:demo:agent-memory:data:src-handover-bad",
                "sourceKey": "handover/bad-span",
                "content": { "text": HANDOVER_TEXT },
                "publishedAt": "2026-01-10T08:30:00+01:00"
            }],
            "renditions": [{
                "key": "rend-bad",
                "revision": { "key": "rev-bad" },
                "occurrenceKey": "rend-bad-1",
                "conversion": { "method": "urn:x-sparkles:demo:agent-memory:data:method-utf8", "version": "1" },
                "mediaType": "text/plain; charset=utf-8",
                "content": { "text": HANDOVER_TEXT }
            }],
            "passages": [{
                "key": "p-bad",
                "revision": { "key": "rev-bad" },
                "rendition": { "key": "rend-bad" },
                "occurrenceKey": "p-bad-1",
                "start": char_start + 1,
                "end": char_end + 1,
                "textDigest": quote_digest,
                "quote": quote
            }]
        }),
    )
    .await;
    assert_eq!(bad_span["isError"], true, "{bad_span}");
    assert_eq!(tool_error(&bad_span), "span-mismatch");

    // Valid Unicode passage + RFC 6901 JSON pointer + ledger Q1/mirror/contrary/runbook claims.
    let batch = mcp_ok(
        &s,
        "agent-ingester",
        "propose_claims",
        json!({
            "idempotencyKey": "demo-2.1-live-full-batch",
            "sourceGraph": G_SOURCES_PUB,
            "proposalGraph": G_PROPOSALS_PUB,
            "revisions": [
                {
                    "key": "rev-handover-live",
                    "source": "urn:x-sparkles:demo:agent-memory:data:src-handover",
                    "sourceKey": "handover/2026-01-live",
                    "content": { "text": HANDOVER_TEXT },
                    "publishedAt": "2026-01-10T08:30:00+01:00"
                },
                {
                    "key": "rev-runbook-live",
                    "source": "urn:x-sparkles:demo:agent-memory:data:src-runbook-audit",
                    "sourceKey": "runbook-audit/2026-03-live",
                    "content": { "text": RUNBOOK_JSON },
                    "publishedAt": "2026-03-01T10:00:00Z"
                }
            ],
            "renditions": [
                {
                    "key": "rend-handover",
                    "revision": { "key": "rev-handover-live" },
                    "occurrenceKey": "rend-handover-1",
                    "conversion": { "method": "urn:x-sparkles:demo:agent-memory:data:method-utf8", "version": "1" },
                    "mediaType": "text/plain; charset=utf-8",
                    "content": { "text": HANDOVER_TEXT }
                }
            ],
            "passages": [
                {
                    "key": "p-handover-ledger",
                    "revision": { "key": "rev-handover-live" },
                    "rendition": { "key": "rend-handover" },
                    "occurrenceKey": "p-handover-ledger-1",
                    "start": char_start,
                    "end": char_end,
                    "textDigest": quote_digest,
                    "quote": quote
                }
            ],
            "references": [
                {
                    "key": "ref-handover-ledger",
                    "occurrenceKey": "ref-handover-ledger-1",
                    "passage": {
                        "revision": { "key": "rev-handover-live" },
                        "rendition": { "key": "rend-handover" },
                        "passage": { "key": "p-handover-ledger" }
                    }
                },
                {
                    "key": "ref-runbook-ptr",
                    "occurrenceKey": "ref-runbook-ptr-1",
                    "structured": {
                        "revision": { "key": "rev-runbook-live" },
                        "pointer": runbook_ptr,
                        "method": {
                            "method": sparkles::evidence::JSON_LEXICAL_UTF8_V1,
                            "version": sparkles::evidence::JSON_LEXICAL_UTF8_VERSION
                        },
                        "valueDigest": runbook_val_digest
                    }
                },
                {
                    "key": "ref-retention-ptr",
                    "occurrenceKey": "ref-retention-ptr-1",
                    "structured": {
                        "revision": { "key": "rev-runbook-live" },
                        "pointer": retention_ptr,
                        "method": {
                            "method": sparkles::evidence::JSON_LEXICAL_UTF8_V1,
                            "version": sparkles::evidence::JSON_LEXICAL_UTF8_VERSION
                        },
                        "valueDigest": retention_val_digest
                    }
                }
            ],
            "claims": [
                {
                    "key": "c-ledger-q1",
                    "occurrenceKey": "live-ledger-q1",
                    "revision": { "key": "rev-handover-live" },
                    "proposition": "<urn:x-sparkles:demo:agent-memory:data:svc-ledger> <urn:x-sparkles:demo:agent-memory:vocab#ownedBy> <urn:x-sparkles:demo:agent-memory:data:team-platform>",
                    "kind": "reported",
                    "polarity": "positive",
                    "author": "urn:x-sparkles:demo:agent-memory:data:agent-ingester",
                    "scope": { "urn:x-sparkles:demo:agent-memory:vocab#domainScope": ["<urn:x-sparkles:demo:agent-memory:data:scope-platform-ops>"] }
                },
                {
                    "key": "c-ledger-mirror",
                    "occurrenceKey": "live-ledger-mirror",
                    "revision": { "key": "rev-handover-live" },
                    "proposition": "<urn:x-sparkles:demo:agent-memory:data:svc-ledger> <urn:x-sparkles:demo:agent-memory:vocab#ownedBy> <urn:x-sparkles:demo:agent-memory:data:team-checkout>",
                    "kind": "reported",
                    "polarity": "positive",
                    "author": "urn:x-sparkles:demo:agent-memory:data:agent-ingester",
                    "scope": { "urn:x-sparkles:demo:agent-memory:vocab#domainScope": ["<urn:x-sparkles:demo:agent-memory:data:scope-platform-ops>"] }
                },
                {
                    "key": "c-ledger-contrary",
                    "occurrenceKey": "live-ledger-contrary",
                    "revision": { "key": "rev-runbook-live" },
                    "proposition": "<urn:x-sparkles:demo:agent-memory:data:svc-ledger> <urn:x-sparkles:demo:agent-memory:vocab#ownedBy> <urn:x-sparkles:demo:agent-memory:data:team-checkout>",
                    "kind": "observation",
                    "polarity": "negative",
                    "author": "urn:x-sparkles:demo:agent-memory:data:agent-ingester",
                    "scope": { "urn:x-sparkles:demo:agent-memory:vocab#domainScope": ["<urn:x-sparkles:demo:agent-memory:data:scope-platform-ops>"] }
                },
                {
                    "key": "c-ledger-runbook",
                    "occurrenceKey": "live-ledger-runbook",
                    "revision": { "key": "rev-runbook-live" },
                    "proposition": "<urn:x-sparkles:demo:agent-memory:data:svc-ledger> <urn:x-sparkles:demo:agent-memory:vocab#hasRunbook> <urn:x-sparkles:demo:agent-memory:data:rb-ledger-failover>",
                    "kind": "observation",
                    "polarity": "positive",
                    "author": "urn:x-sparkles:demo:agent-memory:data:agent-ingester",
                    "scope": { "urn:x-sparkles:demo:agent-memory:vocab#domainScope": ["<urn:x-sparkles:demo:agent-memory:data:scope-platform-ops>"] }
                }
            ],
            "links": [
                {
                    "key": "link-handover-supports",
                    "occurrenceKey": "link-handover-supports-1",
                    "target": { "key": "c-ledger-q1" },
                    "evidence": { "key": "ref-handover-ledger" },
                    "relation": "supports",
                    "author": "urn:x-sparkles:demo:agent-memory:data:agent-ingester"
                },
                {
                    "key": "link-runbook-supports",
                    "occurrenceKey": "link-runbook-supports-1",
                    "target": { "key": "c-ledger-runbook" },
                    "evidence": { "key": "ref-runbook-ptr" },
                    "relation": "supports",
                    "author": "urn:x-sparkles:demo:agent-memory:data:agent-ingester"
                },
                {
                    "key": "link-retention-supports",
                    "occurrenceKey": "link-retention-supports-1",
                    "target": { "key": "c-ledger-runbook" },
                    "evidence": { "key": "ref-retention-ptr" },
                    "relation": "supports",
                    "author": "urn:x-sparkles:demo:agent-memory:data:agent-ingester"
                },
                {
                    "key": "link-contradicts",
                    "occurrenceKey": "link-contradicts-1",
                    "target": { "key": "c-ledger-mirror" },
                    "evidence": { "key": "ref-runbook-ptr" },
                    "relation": "contradicts",
                    "author": "urn:x-sparkles:demo:agent-memory:data:agent-ingester"
                }
            ]
        }),
    )
    .await;
    assert_eq!(batch["committed"], true, "{batch}");

    let c_billing = record_by_key(&first, "c-billing-oncall");
    let c_ledger_q1 = record_by_key(&batch, "c-ledger-q1");
    let c_ledger_mirror = record_by_key(&batch, "c-ledger-mirror");
    let c_ledger_runbook = record_by_key(&batch, "c-ledger-runbook");

    // 6. Accept billing-oncall and ledger-q1 via MCP `review_claims`; NeedsEvidence -> Accepted
    //    supersession on ledger-runbook; stale `ifHead` -> 409 head-changed.
    let h0 = head(&s, DS);
    let accepted_initial = mcp_ok(
        &s,
        "reviewer-claire",
        "review_claims",
        json!({
            "policy": "ops-memory",
            "policyVersion": 1,
            "ifHead": h0,
            "idempotencyKey": "demo-2.1-live-accept-initial",
            "decisions": [
                { "key": "d-billing", "target": c_billing["iri"], "targetDigest": c_billing["recordDigest"], "disposition": "accepted" },
                { "key": "d-ledger-q1", "target": c_ledger_q1["iri"], "targetDigest": c_ledger_q1["recordDigest"], "disposition": "accepted" },
                { "key": "d-runbook-ne", "target": c_ledger_runbook["iri"], "targetDigest": c_ledger_runbook["recordDigest"], "disposition": "needsEvidence" }
            ]
        }),
    )
    .await;
    assert_eq!(accepted_initial["committed"], true, "{accepted_initial}");
    assert_eq!(
        accepted_initial["changed"]["inserted"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "{accepted_initial}"
    );
    let pre_withdrawal_commit = accepted_initial["commit"].as_u64().unwrap();

    // Stale `ifHead` returns 409 head-changed.
    let stale_r = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims/review"),
        "reviewer-claire",
        Some(&json!({
            "policy": "ops-memory",
            "policyVersion": 1,
            "ifHead": h0,
            "decisions": [{
                "key": "d-stale",
                "target": c_ledger_runbook["iri"],
                "targetDigest": c_ledger_runbook["recordDigest"],
                "disposition": "accepted"
            }]
        })),
    )
    .await;
    assert_eq!(stale_r.status, StatusCode::CONFLICT, "{}", stale_r.text());
    assert_eq!(stale_r.json()["code"], "head-changed");

    // Supersede NeedsEvidence decision with Accepted via HTTP `/claims/review`.
    let d_runbook_ne_iri = accepted_initial["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "d-runbook-ne")
        .unwrap()["iri"]
        .clone();
    let d_ledger_q1_iri = accepted_initial["decisions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["key"] == "d-ledger-q1")
        .unwrap()["iri"]
        .clone();
    let superseded_r = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims/review"),
        "reviewer-claire",
        Some(&json!({
            "policy": "ops-memory",
            "policyVersion": 1,
            "ifHead": head(&s, DS),
            "idempotencyKey": "demo-2.1-live-supersede-runbook",
            "decisions": [{
                "key": "d-runbook-acc",
                "target": c_ledger_runbook["iri"],
                "targetDigest": c_ledger_runbook["recordDigest"],
                "supersedes": d_runbook_ne_iri,
                "disposition": "accepted"
            }]
        })),
    )
    .await;
    assert_eq!(
        superseded_r.status,
        StatusCode::OK,
        "{}",
        superseded_r.text()
    );
    assert_eq!(
        superseded_r.json()["changed"]["inserted"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // 7. `review-conflict-refusal`: accepting mirror claim with contrary evidence fails
    //    with `409 evidence-conflict` on BOTH HTTP and MCP with 0 writes committed.
    let head_before_conflict = head(&s, DS);
    let conflict_payload = json!({
        "policy": "ops-memory",
        "policyVersion": 1,
        "ifHead": head_before_conflict,
        "decisions": [{
            "key": "d-mirror",
            "target": c_ledger_mirror["iri"],
            "targetDigest": c_ledger_mirror["recordDigest"],
            "disposition": "accepted"
        }]
    });
    let conflict_http = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims/review"),
        "reviewer-claire",
        Some(&conflict_payload),
    )
    .await;
    assert_eq!(
        conflict_http.status,
        StatusCode::CONFLICT,
        "{}",
        conflict_http.text()
    );
    assert_eq!(conflict_http.json()["code"], "evidence-conflict");
    let conflict_mcp = mcp_call(&s, "reviewer-claire", "review_claims", conflict_payload).await;
    assert_eq!(conflict_mcp["isError"], true, "{conflict_mcp}");
    assert_eq!(tool_error(&conflict_mcp), "evidence-conflict");
    assert_eq!(head(&s, DS), head_before_conflict);

    // 8. `withdraw-and-refuse-reaccept`: withdraw via MCP, exact replay via HTTP with empty
    //    `changed`, re-accept blocked with `409 target-withdrawn`.
    let withdraw_payload = json!({
        "ifHead": head(&s, DS),
        "idempotencyKey": "demo-2.1-withdraw-ledger-q1",
        "withdrawals": [{
            "key": "w1",
            "target": c_ledger_q1["iri"],
            "targetDigest": c_ledger_q1["recordDigest"]
        }]
    });
    let withdrawn = mcp_ok(
        &s,
        "agent-ingester",
        "withdraw_claims",
        withdraw_payload.clone(),
    )
    .await;
    assert_eq!(withdrawn["committed"], true, "{withdrawn}");
    assert_eq!(
        withdrawn["changed"]["supportsEnded"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(withdrawn["changed"]["removed"].as_array().unwrap().len(), 1);

    let withdraw_replay_r = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims/withdraw"),
        "agent-ingester",
        Some(&withdraw_payload),
    )
    .await;
    assert_eq!(
        withdraw_replay_r.status,
        StatusCode::OK,
        "{}",
        withdraw_replay_r.text()
    );
    let wr = withdraw_replay_r.json();
    assert_eq!(wr["committed"], false, "{wr}");
    assert_eq!(wr["replayed"], true, "{wr}");
    assert_eq!(wr["operation"], withdrawn["operation"]);
    assert_eq!(wr["commit"], withdrawn["commit"]);
    assert!(
        wr["changed"]["removed"].as_array().unwrap().is_empty(),
        "{wr}"
    );
    assert!(
        wr["changed"]["supportsEnded"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{wr}"
    );

    let reaccept_r = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims/review"),
        "reviewer-claire",
        Some(&json!({
            "policy": "ops-memory",
            "policyVersion": 1,
            "ifHead": head(&s, DS),
            "decisions": [{
                "key": "d-reaccept",
                "target": c_ledger_q1["iri"],
                "targetDigest": c_ledger_q1["recordDigest"],
                "supersedes": d_ledger_q1_iri,
                "disposition": "accepted"
            }]
        })),
    )
    .await;
    assert_eq!(
        reaccept_r.status,
        StatusCode::CONFLICT,
        "{}",
        reaccept_r.text()
    );
    assert_eq!(reaccept_r.json()["code"], "target-withdrawn");

    // 9. Live Q01 at head vs live bitemporal `at=commit:<pre_withdrawal_commit>` over BOTH
    //    HTTP SPARQL and MCP `sparql_query`.
    let q01_head_http = http_sparql(&s, DS, "public-agent", Q01, None).await;
    let head_rows = q01_head_http["results"]["bindings"].as_array().unwrap();
    assert_eq!(
        head_rows.len(),
        2,
        "billing + runbook remain after withdrawal: {q01_head_http}"
    );
    let q01_head_raw = mcp_call(
        &s,
        "public-agent",
        "sparql_query",
        json!({"query": Q01, "format": "json"}),
    )
    .await;
    assert_eq!(q01_head_raw["isError"], false, "{q01_head_raw}");
    let q01_head_mcp: J =
        serde_json::from_str(q01_head_raw["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        q01_head_mcp["rows"].as_array().unwrap().len(),
        2,
        "{q01_head_mcp}"
    );

    // At the historical pre-withdrawal commit, ledger Q1 ownership is still present!
    let at_sel = format!("commit:{pre_withdrawal_commit}");
    let q01_hist_http = http_sparql(&s, DS, "public-agent", Q01, Some(&at_sel)).await;
    let hist_subjects: BTreeSet<String> = q01_hist_http["results"]["bindings"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["subject"]["value"].as_str().unwrap().to_string())
        .collect();
    assert!(
        hist_subjects.contains("urn:x-sparkles:demo:agent-memory:data:svc-ledger"),
        "pre-withdrawal commit must retain ledger Q1 ownership: {q01_hist_http}"
    );
    let q01_hist_raw = mcp_call(
        &s,
        "public-agent",
        "sparql_query",
        json!({"query": Q01, "at": at_sel, "format": "json"}),
    )
    .await;
    assert_eq!(q01_hist_raw["isError"], false, "{q01_hist_raw}");
    let q01_hist_mcp: J =
        serde_json::from_str(q01_hist_raw["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        q01_hist_mcp["rows"].as_array().unwrap().len(),
        q01_hist_http["results"]["bindings"]
            .as_array()
            .unwrap()
            .len()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn demo21_role_scoped_visibility_and_hidden_vs_missing_equivalence() {
    let s = demo_server(vec!["--mcp-allow-update"]);
    configure_evidence_from_manifest(&s).await;

    // Part A: Load the full 560-quad static Demo 2.1 TriG dataset into `ops-memory-static`
    // and verify Q01..Q06 over live HTTP SPARQL + MCP `sparql_query` with real role grants.
    let static_ds = s
        .state
        .attach("ops-memory-static", DbType::Mem, None)
        .unwrap();
    static_ds
        .store
        .load(&[Source::from_bytes(
            CLAIMS_TRIG.as_bytes().to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();

    let exp_q01: J = serde_json::from_str(EXP_Q01).unwrap();
    let exp_q04: J = serde_json::from_str(EXP_Q04).unwrap();
    let exp_q05: J = serde_json::from_str(EXP_Q05).unwrap();
    let exp_q06: J = serde_json::from_str(EXP_Q06).unwrap();

    for (name, query, expected_rows) in [
        ("Q01", Q01, exp_q01["rows"].as_array().unwrap().len()),
        ("Q04", Q04, exp_q04["rows"].as_array().unwrap().len()),
        ("Q05", Q05, exp_q05["rows"].as_array().unwrap().len()),
    ] {
        let http_res = http_sparql(&s, "ops-memory-static", "public-agent", query, None).await;
        assert_eq!(
            http_res["results"]["bindings"].as_array().unwrap().len(),
            expected_rows,
            "{name} HTTP row count mismatch"
        );
        let mcp_raw = mcp_call(
            &s,
            "public-agent",
            "sparql_query",
            json!({"dataset": "ops-memory-static", "query": query, "format": "json"}),
        )
        .await;
        assert_eq!(mcp_raw["isError"], false, "{name} MCP error: {mcp_raw}");
        let mcp_res: J =
            serde_json::from_str(mcp_raw["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(
            mcp_res["rows"].as_array().unwrap().len(),
            expected_rows,
            "{name} MCP row count mismatch: {mcp_res}"
        );
    }

    // Q02 and Q03 with outer VALUES clauses.
    let q02_bound = Q02.replacen(
        "WHERE {",
        "WHERE {\n  VALUES (?asOf ?validAt ?policy) { (\"2026-01-20T00:00:00Z\"^^xsd:dateTime \"2026-01-20T00:00:00Z\"^^xsd:dateTime \"definiteOnly\") }",
        1,
    );
    let q02_res = http_sparql(&s, "ops-memory-static", "public-agent", &q02_bound, None).await;
    assert_eq!(
        q02_res["results"]["bindings"].as_array().unwrap().len(),
        3,
        "{q02_res}"
    );

    let q03_bound = Q03.replacen(
        "WHERE {",
        "WHERE {\n  VALUES (?asOf ?validFrom ?validTo ?policy) { (\"2026-03-05T00:00:00Z\"^^xsd:dateTime \"2026-02-01T00:00:00Z\"^^xsd:dateTime \"2026-03-01T00:00:00Z\"^^xsd:dateTime \"definiteOnly\") }",
        1,
    );
    let q03_res = http_sparql(&s, "ops-memory-static", "public-agent", &q03_bound, None).await;
    assert_eq!(
        q03_res["results"]["bindings"].as_array().unwrap().len(),
        5,
        "{q03_res}"
    );

    // Q06 role-scoped visibility via live graph grants (no FROM NAMED needed on live server).
    let sec_q06 = http_sparql(&s, "ops-memory-static", "security-reviewer", Q06, None).await;
    let pub_q06 = http_sparql(&s, "ops-memory-static", "public-agent", Q06, None).await;
    assert_eq!(
        sec_q06["results"]["bindings"].as_array().unwrap().len(),
        exp_q06["roles"]["role:security-reviewer"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        "{sec_q06}"
    );
    assert_eq!(
        pub_q06["results"]["bindings"].as_array().unwrap().len(),
        exp_q06["roles"]["role:public-agent"]["rows"]
            .as_array()
            .unwrap()
            .len(),
        "{pub_q06}"
    );

    // Part B: Live authenticated hidden-vs-missing resolve equivalence across HTTP and MCP.
    let replay: J = serde_json::from_str(REPLAY_JSON).unwrap();
    let scenario = replay["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "auth-hidden-vs-missing-equivalence")
        .unwrap();
    let sec_req = &scenario["liveAuthenticatedSetup"]["request"];
    let minted_r = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims"),
        "security-reviewer",
        Some(sec_req),
    )
    .await;
    assert_eq!(minted_r.status, StatusCode::OK, "{}", minted_r.text());
    let minted_iri = record_by_key(&minted_r.json(), "c-security-escalation")["iri"]
        .as_str()
        .unwrap()
        .to_string();

    let hidden_probe = json!({
        "references": [{ "key": "probe", "record": { "iri": minted_iri, "kinds": ["Claim"] } }]
    });
    let missing_probe = scenario["missingProbe"].clone();

    // Positive control: security-reviewer resolves the minted restricted claim on HTTP & MCP.
    let sec_http = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims/resolve"),
        "security-reviewer",
        Some(&hidden_probe),
    )
    .await;
    assert_eq!(sec_http.status, StatusCode::OK, "{}", sec_http.text());
    assert_eq!(sec_http.json()["resolved"][0]["record"]["iri"], minted_iri);

    let sec_mcp = mcp_ok(
        &s,
        "security-reviewer",
        "resolve_evidence",
        hidden_probe.clone(),
    )
    .await;
    assert_eq!(sec_mcp["resolved"][0]["record"]["iri"], minted_iri);

    // Negative control: public-agent gets identical normalized 422 evidence-unavailable
    // envelopes for the minted restricted IRI and the missing UUID IRI on BOTH HTTP and MCP!
    let norm = |mut v: J| -> J {
        if let Some(o) = v.as_object_mut() {
            o.remove("requestId");
        }
        v
    };
    let pub_hidden_http = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims/resolve"),
        "public-agent",
        Some(&hidden_probe),
    )
    .await;
    let pub_missing_http = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims/resolve"),
        "public-agent",
        Some(&missing_probe),
    )
    .await;
    assert_eq!(pub_hidden_http.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(pub_missing_http.status, StatusCode::UNPROCESSABLE_ENTITY);
    let expected_body = scenario["expectedEquivalentResponse"]["body"].clone();
    assert_eq!(norm(pub_hidden_http.json()), expected_body);
    assert_eq!(norm(pub_missing_http.json()), expected_body);

    let pub_hidden_mcp = mcp_call(&s, "public-agent", "resolve_evidence", hidden_probe).await;
    let pub_missing_mcp = mcp_call(&s, "public-agent", "resolve_evidence", missing_probe).await;
    assert_eq!(pub_hidden_mcp["isError"], true);
    assert_eq!(pub_missing_mcp["isError"], true);
    assert_eq!(tool_error(&pub_hidden_mcp), "evidence-unavailable");
    assert_eq!(tool_error(&pub_missing_mcp), "evidence-unavailable");
    assert_eq!(
        pub_hidden_mcp["content"][0]["text"], pub_missing_mcp["content"][0]["text"],
        "MCP hidden vs missing error text must be identical"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn demo21_c33_approval_queue_handoff_resources_and_ontology_v2_rollback() {
    let s = demo_server(vec!["--mcp-allow-update"]);
    configure_evidence_from_manifest(&s).await;

    // Seed one accepted public claim so the 10 managed C25 evidence graphs are non-empty
    // and we can verify rollback leaves all 10 completely untouched.
    let replay: J = serde_json::from_str(REPLAY_JSON).unwrap();
    let propose_req = &replay["scenarios"][0]["request"];
    let proposed = mcp_ok(&s, "agent-ingester", "propose_claims", propose_req.clone()).await;
    let c_billing = record_by_key(&proposed, "c-billing-oncall");
    let _accepted = mcp_ok(
        &s,
        "reviewer-claire",
        "review_claims",
        json!({
            "policy": "ops-memory",
            "policyVersion": 1,
            "ifHead": head(&s, DS),
            "decisions": [{
                "key": "d-billing",
                "target": c_billing["iri"],
                "targetDigest": c_billing["recordDigest"],
                "disposition": "accepted"
            }]
        }),
    )
    .await;

    // =========================================================================
    // 1. C33 Approval Queue for `sparql_update` (`memory.json` format 5)
    // =========================================================================
    let mem_put = http_json(
        &s,
        "PUT",
        &format!("/api/v1/datasets/{DS}/settings/memory"),
        "reviewer-claire",
        Some(&json!({
            "agents": {
                "agent-ingester": {
                    "conversationFacts": "review",
                    "sparqlUpdates": "review"
                }
            }
        })),
    )
    .await;
    assert_eq!(mem_put.status, StatusCode::OK, "{}", mem_put.text());
    let mem_disk: J = serde_json::from_slice(
        &std::fs::read(
            s.state
                .get(DS)
                .unwrap()
                .store
                .root()
                .unwrap()
                .join("memory.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        mem_disk["format"], 5,
        "sparqlUpdates review stamps format 5"
    );

    let head_before_update = head(&s, DS);
    let candidate_update = format!(
        "INSERT DATA {{ GRAPH <{G_ENTITIES}> {{ <urn:x-sparkles:demo:agent-memory:data:svc-ledger> <urn:x-sparkles:demo:agent-memory:vocab#approvalTag> \"pending-v1\" }} }}"
    );
    // Dry run must NOT create the review branch or advance main.
    let dry = mcp_ok(
        &s,
        "agent-ingester",
        "sparql_update",
        json!({"update": candidate_update, "dryRun": true}),
    )
    .await;
    assert_eq!(dry["reviewRequired"], true, "{dry}");
    assert_eq!(
        dry["reviewBranch"], "proposals.agent-ingester.updates",
        "{dry}"
    );
    assert!(
        s.state
            .get(DS)
            .unwrap()
            .store
            .branch_info("proposals.agent-ingester.updates")
            .is_err(),
        "dryRun must not create the review branch"
    );
    assert_eq!(head(&s, DS), head_before_update);

    // Committing update redirects to `proposals.agent-ingester.updates`; `main` is untouched!
    let held = mcp_ok(
        &s,
        "agent-ingester",
        "sparql_update",
        json!({"update": candidate_update, "message": "Tag ledger service"}),
    )
    .await;
    assert_eq!(held["committed"], true, "{held}");
    assert_eq!(held["reviewRequired"], true, "{held}");
    assert_eq!(held["branch"], "proposals.agent-ingester.updates", "{held}");
    assert!(
        held["notice"].as_str().unwrap().contains("review"),
        "{held}"
    );
    assert_eq!(
        head(&s, DS),
        head_before_update,
        "C33 gate: redirected update must commit nothing to main"
    );

    // Review inbox and MCP `sparkles://{ds}/memory/review` surface the pending proposal branch.
    let inbox_r = http_json(
        &s,
        "GET",
        &format!("/api/v1/datasets/{DS}/memory/inbox"),
        "reviewer-claire",
        None,
    )
    .await;
    assert_eq!(inbox_r.status, StatusCode::OK, "{}", inbox_r.text());
    let branches_in_inbox = inbox_r.json()["branches"].as_array().unwrap().clone();
    assert!(
        branches_in_inbox
            .iter()
            .any(|b| b["name"] == "proposals.agent-ingester.updates" && b["kind"] == "proposal"),
        "{branches_in_inbox:?}"
    );
    let review_res = modern(
        &s.app,
        "resources/read",
        json!({"uri": format!("sparkles://{DS}/memory/review")}),
        &[("authorization", &b("reviewer-claire"))],
    )
    .await;
    let review_body: J = serde_json::from_str(
        review_res.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(review_body["open"].as_u64().unwrap() >= 1, "{review_body}");

    // Human reviewer approves by merging `proposals.agent-ingester.updates` into `main`.
    let preview_inbox = mcp_ok(
        &s,
        "reviewer-claire",
        "merge_branch",
        json!({"source": "proposals.agent-ingester.updates", "dryRun": true}),
    )
    .await;
    assert_eq!(preview_inbox["mergeable"], true, "{preview_inbox}");
    let merged_inbox = mcp_ok(
        &s,
        "reviewer-claire",
        "merge_branch",
        json!({
            "source": "proposals.agent-ingester.updates",
            "dryRun": false,
            "expect": preview_inbox["expect"]
        }),
    )
    .await;
    assert_eq!(merged_inbox["committed"], true, "{merged_inbox}");
    assert!(head(&s, DS) > head_before_update);

    // =========================================================================
    // 2. C33 MCP Data-Change Resources (`graphs/`, `entities/`, `queries/.../results`)
    // =========================================================================
    let templates_r = modern(
        &s.app,
        "resources/templates/list",
        json!({}),
        &[("authorization", &b("reviewer-claire"))],
    )
    .await;
    let templates_rpc = templates_r.rpc();
    let tmpl_uris: Vec<&str> = templates_rpc["result"]["resourceTemplates"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["uriTemplate"].as_str().unwrap())
        .collect();
    assert!(
        tmpl_uris.contains(&"sparkles://{dataset}/graphs/{graph}"),
        "{tmpl_uris:?}"
    );
    assert!(
        tmpl_uris.contains(&"sparkles://{dataset}/entities/{iri}"),
        "{tmpl_uris:?}"
    );
    assert!(
        tmpl_uris.contains(&"sparkles://{dataset}/queries/{query}/results"),
        "{tmpl_uris:?}"
    );

    // Register a stored query so we can read & watch `queries/accepted_services/results`.
    let sq_put = http_json(
        &s,
        "PUT",
        &format!("/api/v1/datasets/{DS}/stored-queries/accepted_services"),
        "reviewer-claire",
        Some(&json!({
            "description": "Count services in entities graph",
            "query": format!("SELECT ?s WHERE {{ GRAPH <{G_ENTITIES}> {{ ?s a <urn:x-sparkles:demo:agent-memory:vocab#Service> }} }} ORDER BY ?s")
        })),
    )
    .await;
    assert!(
        sq_put.status == StatusCode::OK || sq_put.status == StatusCode::CREATED,
        "{}",
        sq_put.text()
    );

    let entities_graph_uri = format!("sparkles://{DS}/graphs/{}", pct_encode(G_ENTITIES));
    let ledger_entity_uri = format!(
        "sparkles://{DS}/entities/{}",
        pct_encode("urn:x-sparkles:demo:agent-memory:data:svc-ledger")
    );
    let query_results_uri = format!("sparkles://{DS}/queries/accepted_services/results");
    let restricted_graph_uri = format!("sparkles://{DS}/graphs/{}", pct_encode(G_PROPOSALS_RES));

    // Read all three data-change resources as public-agent.
    let g_read = modern(
        &s.app,
        "resources/read",
        json!({"uri": entities_graph_uri}),
        &[("authorization", &b("public-agent"))],
    )
    .await;
    let g_json: J = serde_json::from_str(
        g_read.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(g_json["graph"], G_ENTITIES, "{g_json}");
    assert!(g_json["quadCount"].as_u64().unwrap() > 0, "{g_json}");

    let e_read = modern(
        &s.app,
        "resources/read",
        json!({"uri": ledger_entity_uri}),
        &[("authorization", &b("public-agent"))],
    )
    .await;
    let e_json: J = serde_json::from_str(
        e_read.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(e_json["exists"], true, "{e_json}");

    let qr_read = modern(
        &s.app,
        "resources/read",
        json!({"uri": query_results_uri}),
        &[("authorization", &b("public-agent"))],
    )
    .await;
    let qr_json: J = serde_json::from_str(
        qr_read.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(qr_json["rows"].as_array().unwrap().len() >= 2, "{qr_json}");

    // Hidden-graph read refusal for public-agent.
    let hidden_g_read = modern(
        &s.app,
        "resources/read",
        json!({"uri": restricted_graph_uri}),
        &[("authorization", &b("public-agent"))],
    )
    .await;
    assert!(
        hidden_g_read.rpc().get("error").is_some(),
        "public-agent must not read restricted graph resource: {}",
        hidden_g_read.body
    );

    // Start fast MCP watchers: one for public-agent (watching entities graph, svc-billing-api,
    // stored query results, and hidden restricted graph) and one for reviewer-claire (watching
    // `sparkles://{ds}/branches` for branch handoff).
    let mcp_srv = McpServer::new(
        s.state.clone(),
        McpConfig {
            allow_update: true,
            watch_interval: Duration::from_millis(20),
            ..McpConfig::default()
        },
    );
    let auth = s.state.auth.as_ref().unwrap();
    let user_principal = |name: &str| {
        let grants = auth
            .policy()
            .identity_grants(&Identity {
                kind: AuthKind::User,
                name: name.to_string(),
                display_name: None,
                groups: Vec::new(),
            })
            .unwrap();
        Principal::new(AuthKind::User, name, Scheme::Basic, Access::of(grants))
    };
    let pub_principal = user_principal("public-agent");
    let claire_principal = user_principal("reviewer-claire");
    let billing_entity_uri = format!(
        "sparkles://{DS}/entities/{}",
        pct_encode("urn:x-sparkles:demo:agent-memory:data:svc-billing-api")
    );
    let mut pub_watcher = mcp_srv.watcher(
        pub_principal,
        &Watch {
            tools: false,
            resources: false,
            uris: vec![
                entities_graph_uri.clone(),
                ledger_entity_uri.clone(),
                billing_entity_uri.clone(),
                query_results_uri.clone(),
                restricted_graph_uri.clone(),
            ],
        },
    );
    let branches_uri = format!("sparkles://{DS}/branches");
    let mut claire_branch_watcher = mcp_srv.watcher(
        claire_principal,
        &Watch {
            tools: false,
            resources: false,
            uris: vec![branches_uri.clone()],
        },
    );

    // Write to a RESTRICTED graph mentioning `svc-billing-api`: `public-agent` watcher must
    // NOT fire any notification!
    let sec_req = &replay["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "auth-hidden-vs-missing-equivalence")
        .unwrap()["liveAuthenticatedSetup"]["request"];
    let sec_mint = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims"),
        "security-reviewer",
        Some(sec_req),
    )
    .await;
    assert_eq!(sec_mint.status, StatusCode::OK, "{}", sec_mint.text());
    let leaked = tokio::time::timeout(Duration::from_millis(180), pub_watcher.next()).await;
    assert!(
        leaked.is_err(),
        "restricted write must never notify public-agent watcher: {leaked:?}"
    );

    // =========================================================================
    // 3. Protected Ontology v2 Migration + C33 Branch Handoff + Atomic Rollback
    // =========================================================================
    let pre_v2_commit = head(&s, DS);
    let evidence_before: Vec<BTreeSet<String>> = EVIDENCE_GRAPHS
        .iter()
        .map(|g| graph_quads_snapshot(&s, g))
        .collect();

    // Worker creates scratch branch `ontology-v2-migration` with `keep: true`.
    let created = mcp_ok(
        &s,
        "agent-ingester",
        "create_branch",
        json!({"name": "ontology-v2-migration", "keep": true, "note": "Ontology v2.0.0 migration"}),
    )
    .await;
    assert_eq!(created["scratch"], true, "{created}");
    assert_eq!(created["creator"], "user:agent-ingester", "{created}");

    // Stage v2 ontology + v2 shapes on `ontology-v2-migration`.
    let clear_v1 = mcp_ok(
        &s,
        "agent-ingester",
        "sparql_update",
        json!({
            "branch": "ontology-v2-migration",
            "update": format!("CLEAR SILENT GRAPH <{G_ONTOLOGY}> ; CLEAR SILENT GRAPH <{G_SHAPES}>")
        }),
    )
    .await;
    assert_eq!(clear_v1["branch"], "ontology-v2-migration", "{clear_v1}");

    let branch_ds = s
        .state
        .branch_dataset(&s.state.get(DS).unwrap(), "ontology-v2-migration")
        .unwrap();
    for (graph, ttl) in [(G_ONTOLOGY, V2_ONTOLOGY), (G_SHAPES, V2_SHAPES)] {
        branch_ds
            .store
            .load(&[Source::from_bytes(
                ttl.as_bytes().to_vec(),
                oxrdfio::RdfFormat::Turtle,
                Some(oxrdf::NamedNode::new(graph).unwrap()),
            )])
            .unwrap();
    }

    // Negative control: `migration/failing-candidate.ttl` must fail v2 SHACL with 2 violations.
    let g_neg = "urn:x-sparkles:demo:agent-memory:graph:candidate-check";
    branch_ds
        .store
        .load(&[Source::from_bytes(
            FAILING_CANDIDATE.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            Some(oxrdf::NamedNode::new(g_neg).unwrap()),
        )])
        .unwrap();
    let neg_shacl = mcp_ok(
        &s,
        "agent-ingester",
        "validate_shacl",
        json!({"branch": "ontology-v2-migration", "graph": g_neg, "shapes": V2_SHAPES}),
    )
    .await;
    assert_eq!(neg_shacl["conforms"], false, "{neg_shacl}");
    assert_eq!(neg_shacl["bySeverity"]["violation"], 2, "{neg_shacl}");
    let _drop_neg = mcp_ok(
        &s,
        "agent-ingester",
        "sparql_update",
        json!({"branch": "ontology-v2-migration", "update": format!("DROP SILENT GRAPH <{g_neg}>")}),
    )
    .await;

    // Base v1 entities also fail v2 shapes until `migration/remediation-patch.ttl` is applied.
    let pre_rem = mcp_ok(
        &s,
        "agent-ingester",
        "validate_shacl",
        json!({"branch": "ontology-v2-migration", "graph": G_ENTITIES, "shapes": V2_SHAPES}),
    )
    .await;
    assert_eq!(pre_rem["conforms"], false, "{pre_rem}");

    branch_ds
        .store
        .load(&[Source::from_bytes(
            REMEDIATION_PATCH.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            Some(oxrdf::NamedNode::new(G_ENTITIES).unwrap()),
        )])
        .unwrap();
    let post_rem = mcp_ok(
        &s,
        "agent-ingester",
        "validate_shacl",
        json!({"branch": "ontology-v2-migration", "graph": G_ENTITIES, "shapes": V2_SHAPES}),
    )
    .await;
    assert_eq!(post_rem["conforms"], true, "{post_rem}");

    // Unauthorized caller cannot hand off another's scratch branch.
    let unauth_handoff = mcp_call(
        &s,
        "public-agent",
        "handoff_branch",
        json!({"name": "ontology-v2-migration", "to": ["user:public-agent"]}),
    )
    .await;
    assert_eq!(unauth_handoff["isError"], true, "{unauth_handoff}");
    assert!(
        matches!(
            tool_error(&unauth_handoff).as_str(),
            "forbidden" | "no-such-branch"
        ),
        "{unauth_handoff}"
    );

    // Worker hands off `ontology-v2-migration` to `reviewer-claire` via MCP `handoff_branch`.
    let handed = mcp_ok(
        &s,
        "agent-ingester",
        "handoff_branch",
        json!({
            "name": "ontology-v2-migration",
            "to": ["user:reviewer-claire"],
            "keep": true,
            "note": "Ontology v2 remediated and validated"
        }),
    )
    .await;
    assert_eq!(handed["creator"], "user:agent-ingester", "{handed}");
    assert_eq!(
        handed["sharedWith"],
        json!(["user:reviewer-claire"]),
        "{handed}"
    );

    // `branches.json` stamps format 7 on disk.
    let branches_disk: J = serde_json::from_slice(
        &std::fs::read(
            s.state
                .get(DS)
                .unwrap()
                .store
                .root()
                .unwrap()
                .join("branches.json"),
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(
        branches_disk["format"], 7,
        "scratch handoff stamps format 7"
    );

    // Claire's `sparkles://{ds}/branches` watcher fires `Change::Updated`!
    let branch_notif = tokio::time::timeout(Duration::from_secs(5), claire_branch_watcher.next())
        .await
        .expect("claire must be notified of handed-off scratch branch");
    assert_eq!(branch_notif, Change::Updated(branches_uri.clone()));

    // Claire sees the handed-off branch in MCP `resources/read` and HTTP `GET /api/v1/datasets/.../branches`.
    let claire_branches_res = modern(
        &s.app,
        "resources/read",
        json!({"uri": branches_uri}),
        &[("authorization", &b("reviewer-claire"))],
    )
    .await;
    let claire_branches_json: J = serde_json::from_str(
        claire_branches_res.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let handed_entry = claire_branches_json["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["name"] == "ontology-v2-migration")
        .unwrap_or_else(|| panic!("handed-off branch missing: {claire_branches_json}"));
    assert_eq!(handed_entry["handedOff"], true, "{handed_entry}");
    assert_eq!(
        handed_entry["creator"], "user:agent-ingester",
        "{handed_entry}"
    );

    let http_branch = http_json(
        &s,
        "GET",
        &format!("/api/v1/datasets/{DS}/branches/ontology-v2-migration"),
        "reviewer-claire",
        None,
    )
    .await;
    assert_eq!(http_branch.status, StatusCode::OK, "{}", http_branch.text());
    assert_eq!(
        http_branch.json()["scratch"]["sharedWith"],
        json!(["user:reviewer-claire"])
    );

    // Claire previews and merges `ontology-v2-migration` into `main`!
    let merge_preview = mcp_ok(
        &s,
        "reviewer-claire",
        "merge_branch",
        json!({"source": "ontology-v2-migration", "dryRun": true}),
    )
    .await;
    assert_eq!(merge_preview["mergeable"], true, "{merge_preview}");
    let merged_v2 = mcp_ok(
        &s,
        "reviewer-claire",
        "merge_branch",
        json!({
            "source": "ontology-v2-migration",
            "dryRun": false,
            "expect": merge_preview["expect"],
            "message": "Approve ontology v2.0.0 migration"
        }),
    )
    .await;
    assert_eq!(merged_v2["committed"], true, "{merged_v2}");
    let v2_merge_commit = head(&s, DS);

    // Public-agent watcher receives `Change::Updated` for `graphs/<g:entities>` and
    // `entities/<svc-ledger>` (promoted to `ops:TierZeroService` by remediation patch in the v2
    // merge), while `entities/<svc-billing-api>` (whose `retentionDays` triple already existed)
    // and the hidden restricted graph do not fire.
    let mut seen_updates = BTreeSet::new();
    for _ in 0..2 {
        if let Ok(Change::Updated(uri)) =
            tokio::time::timeout(Duration::from_secs(5), pub_watcher.next()).await
        {
            seen_updates.insert(uri);
        }
    }
    assert!(
        seen_updates.contains(&entities_graph_uri),
        "expected graph data-change notification, got {seen_updates:?}"
    );
    assert!(
        seen_updates.contains(&ledger_entity_uri),
        "expected entity data-change notification for svc-ledger, got {seen_updates:?}"
    );
    assert!(
        !seen_updates.contains(&billing_entity_uri),
        "unchanged svc-billing-api must not fire spurious update: {seen_updates:?}"
    );
    assert!(
        !seen_updates.contains(&restricted_graph_uri),
        "restricted graph must never notify public-agent"
    );

    // Insert a new Service entity into `g:entities` so `queries/accepted_services/results`
    // fires `Change::Updated` too!
    let add_service = mcp_ok(
        &s,
        "reviewer-claire",
        "sparql_update",
        json!({
            "update": format!("INSERT DATA {{ GRAPH <{G_ENTITIES}> {{ <urn:x-sparkles:demo:agent-memory:data:svc-notify-probe> a <urn:x-sparkles:demo:agent-memory:vocab#Service> }} }}")
        }),
    )
    .await;
    assert_eq!(add_service["committed"], true, "{add_service}");
    let mut saw_query_update = false;
    for _ in 0..4 {
        if let Ok(Change::Updated(uri)) =
            tokio::time::timeout(Duration::from_secs(3), pub_watcher.next()).await
        {
            if uri == query_results_uri {
                saw_query_update = true;
                break;
            }
        } else {
            break;
        }
    }
    assert!(
        saw_query_update,
        "expected stored query results data-change notification for {query_results_uri}"
    );

    // Clean up probe service before rollback so rollback cleanly reverts v2_merge_commit -> pre_v2_commit.
    let _rm_service = mcp_ok(
        &s,
        "reviewer-claire",
        "sparql_update",
        json!({
            "update": format!("DELETE DATA {{ GRAPH <{G_ENTITIES}> {{ <urn:x-sparkles:demo:agent-memory:data:svc-notify-probe> a <urn:x-sparkles:demo:agent-memory:vocab#Service> }} }}")
        }),
    )
    .await;
    let head_before_rollback = head(&s, DS);

    // Atomic inverse RDF Patch rollback from `head_before_rollback` back to `pre_v2_commit`.
    let diff_r = call(
        &s.app,
        "GET",
        &format!(
            "/api/v1/datasets/{DS}/diff?from=commit:{head_before_rollback}&to=commit:{pre_v2_commit}&format=patch"
        ),
        &[("authorization", &b("reviewer-claire"))],
        "",
    )
    .await;
    assert_eq!(diff_r.status, StatusCode::OK, "{}", diff_r.text());
    let inverse_patch = diff_r.text();
    assert!(
        !inverse_patch.trim().is_empty(),
        "inverse patch must be non-empty"
    );

    let rollback_out = mcp_ok(
        &s,
        "reviewer-claire",
        "sparql_update",
        json!({
            "patch": inverse_patch,
            "ifHead": head_before_rollback,
            "message": "Append-only rollback to ontology v1.0.0"
        }),
    )
    .await;
    assert_eq!(rollback_out["committed"], true, "{rollback_out}");

    // Verify rollback invariants:
    // 1. Append-only history retains v2 ontology at `commit:<v2_merge_commit>`.
    let v2_hist = http_sparql(
        &s,
        DS,
        "public-agent",
        &format!(
            "ASK {{ GRAPH <{G_ONTOLOGY}> {{ <urn:x-sparkles:demo:agent-memory:vocab#TierZeroService> ?p ?o }} }}"
        ),
        Some(&format!("commit:{v2_merge_commit}")),
    )
    .await;
    assert_eq!(
        v2_hist["boolean"], true,
        "v2 must remain retained in history"
    );

    // 2. Current head no longer has v2 `TierZeroService` and conforms to v1 shapes.
    let v1_now = http_sparql(
        &s,
        DS,
        "public-agent",
        &format!(
            "ASK {{ GRAPH <{G_ONTOLOGY}> {{ <urn:x-sparkles:demo:agent-memory:vocab#TierZeroService> ?p ?o }} }}"
        ),
        None,
    )
    .await;
    assert_eq!(v1_now["boolean"], false, "current head must be back on v1");
    let shacl_after = mcp_ok(
        &s,
        "reviewer-claire",
        "validate_shacl",
        json!({"graph": G_ENTITIES, "shapes": V1_SHAPES}),
    )
    .await;
    assert_eq!(shacl_after["conforms"], true, "{shacl_after}");

    // 3. All 10 managed C25 evidence graphs are 100% untouched!
    let evidence_after: Vec<BTreeSet<String>> = EVIDENCE_GRAPHS
        .iter()
        .map(|g| graph_quads_snapshot(&s, g))
        .collect();
    assert_eq!(
        evidence_after, evidence_before,
        "rollback must leave all 10 managed C25 evidence graphs untouched"
    );
}

/// P1-1 + fail-closed policy read: a reviewed principal retaining target merge write cannot
/// self-approve its own queued update via MCP `merge_branch`, HTTP `POST /$/merge`, or HTTP
/// `POST /$/cherry-pick`, and unreadable/future `memory.json` fails closed instead of
/// reverting to immediate mode.
#[tokio::test(flavor = "multi_thread")]
async fn demo21_r1_p1_1_self_approval_refused_across_mcp_and_http() {
    let s = demo_server(vec!["--mcp-allow-update"]);
    let mem_put = http_json(
        &s,
        "PUT",
        &format!("/api/v1/datasets/{DS}/settings/memory"),
        "reviewer-claire",
        Some(&json!({
            "agents": {
                "agent-ingester": {
                    "sparqlUpdates": "review"
                }
            }
        })),
    )
    .await;
    assert_eq!(mem_put.status, StatusCode::OK, "{}", mem_put.text());

    let head_before = head(&s, DS);
    let held = mcp_ok(
        &s,
        "agent-ingester",
        "sparql_update",
        json!({
            "update": format!(
                "INSERT DATA {{ GRAPH <{G_ENTITIES}> {{ <urn:x-sparkles:demo:agent-memory:data:svc-ledger> <urn:x-sparkles:demo:agent-memory:vocab#selfApproveProbe> \"v1\" }} }}"
            ),
            "message": "Queued candidate"
        }),
    )
    .await;
    assert_eq!(held["branch"], "proposals.agent-ingester.updates", "{held}");
    let queued_commit = held["commit"].as_u64().unwrap();
    assert_eq!(head(&s, DS), head_before);

    // 1. Worker attempts MCP merge_branch (dryRun true and false) -> 403 forbidden.
    for dry_run in [true, false] {
        let mut args = json!({
            "source": "proposals.agent-ingester.updates",
            "dryRun": dry_run
        });
        if !dry_run {
            args["expect"] = json!({"source": queued_commit, "target": head_before});
        }
        let denied = mcp_call(&s, "agent-ingester", "merge_branch", args).await;
        assert_eq!(denied["isError"], true, "dryRun={dry_run}: {denied}");
        assert_eq!(
            tool_error(&denied),
            "forbidden",
            "dryRun={dry_run}: {denied}"
        );
        assert_eq!(head(&s, DS), head_before, "main must stay unchanged");
    }

    // 2. Worker attempts HTTP POST /api/v1/datasets/{DS}/merge -> 403 forbidden.
    let http_merge = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/merge"),
        "agent-ingester",
        Some(&json!({"source": "proposals.agent-ingester.updates"})),
    )
    .await;
    assert_eq!(
        http_merge.status,
        StatusCode::FORBIDDEN,
        "{}",
        http_merge.text()
    );
    assert_eq!(head(&s, DS), head_before);

    // 3. Worker attempts HTTP POST /api/v1/datasets/{DS}/cherry-pick -> 403 forbidden.
    let http_pick = http_json(
        &s,
        "POST",
        &format!(
            "/api/v1/datasets/{DS}/cherry-pick?source=proposals.agent-ingester.updates&commit={queued_commit}"
        ),
        "agent-ingester",
        Some(&json!({})),
    )
    .await;
    assert_eq!(
        http_pick.status,
        StatusCode::FORBIDDEN,
        "{}",
        http_pick.text()
    );
    assert_eq!(head(&s, DS), head_before);

    // 4. Fail-closed policy check: an unsupported future format in `memory.json` must
    // refuse writes and merges instead of falling back to immediate mode.
    let mem_path = s
        .state
        .get(DS)
        .unwrap()
        .store
        .root()
        .unwrap()
        .join("memory.json");
    let saved_mem = std::fs::read(&mem_path).unwrap();
    std::fs::write(&mem_path, br#"{"format":99,"agents":{}}"#).unwrap();
    let fail_closed_update = mcp_call(
        &s,
        "agent-ingester",
        "sparql_update",
        json!({
            "update": format!(
                "INSERT DATA {{ GRAPH <{G_ENTITIES}> {{ <urn:x:fc> <urn:x:p> \"no\" }} }}"
            )
        }),
    )
    .await;
    assert_eq!(fail_closed_update["isError"], true, "{fail_closed_update}");
    assert_eq!(
        head(&s, DS),
        head_before,
        "fail-closed must not write to main"
    );
    std::fs::write(&mem_path, saved_mem).unwrap();

    // 5. Eligible reviewer approves and merges -> main advances.
    let preview = mcp_ok(
        &s,
        "reviewer-claire",
        "merge_branch",
        json!({"source": "proposals.agent-ingester.updates", "dryRun": true}),
    )
    .await;
    let merged = mcp_ok(
        &s,
        "reviewer-claire",
        "merge_branch",
        json!({
            "source": "proposals.agent-ingester.updates",
            "dryRun": false,
            "expect": preview["expect"]
        }),
    )
    .await;
    assert_eq!(merged["committed"], true, "{merged}");
    assert!(
        head(&s, DS) > head_before,
        "main must advance after reviewer approval"
    );
}

/// P1-2: a handed-off recipient with narrower read grants on the source branch and wider
/// write grants on the target branch cannot copy source-hidden data into the target.
#[tokio::test(flavor = "multi_thread")]
async fn demo21_r1_p1_2_handoff_asymmetric_source_hidden_data_refused() {
    let hash = |u: &str| hash_password_with(&format!("{u}-pw"), 8, 1, 1).unwrap();
    let g_pub = "urn:x-sparkles:asym:public";
    let g_sec = "urn:x-sparkles:asym:secret";
    let s = build(Fixture {
        mcp: Some(vec!["--mcp-allow-update"]),
        extra: format!(
            r#"
[[users]]
name = "creator"
password = "{creator}"
datasets = {{ "asym" = "admin" }}

[[users]]
name = "recipient"
password = "{recipient}"
[[users.grants]]
dataset = "asym"
branches = ["main"]
level = "write"
graphs = ["{g_pub}", "{g_sec}"]
[[users.grants]]
dataset = "asym"
branches = ["scratch-*"]
level = "read"
graphs = ["{g_pub}"]
"#,
            creator = hash("creator"),
            recipient = hash("recipient"),
        ),
        ..Default::default()
    });
    let _ds = s.state.attach("asym", DbType::Persistent, None).unwrap();

    // Creator writes secret data on scratch-secret and hands it off to recipient.
    let created = tool(
        &s.app,
        "create_branch",
        json!({"dataset": "asym", "name": "scratch-secret"}),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(created["isError"], false, "{created}");
    let wrote_sec = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "asym",
            "branch": "scratch-secret",
            "update": format!("INSERT DATA {{ GRAPH <{g_sec}> {{ <urn:x:s> <urn:x:p> \"classified\" }} }}")
        }),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(wrote_sec["isError"], false, "{wrote_sec}");
    let handed = tool(
        &s.app,
        "handoff_branch",
        json!({"dataset": "asym", "name": "scratch-secret", "to": ["user:recipient"]}),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(handed["isError"], false, "{handed}");

    let ds = s.state.get("asym").unwrap();
    let src_head = ds
        .store
        .branch_info("scratch-secret")
        .unwrap()
        .head
        .unwrap()
        .seq;
    let main_head = ds.store.head_commit().seq;

    // Recipient has write on g_sec on main, but CANNOT read g_sec on scratch-secret:
    // both dryRun true and dryRun false must be refused!
    let dry = tool(
        &s.app,
        "merge_branch",
        json!({"dataset": "asym", "source": "scratch-secret", "target": "main", "dryRun": true, "changes": 10}),
        &[("authorization", &b("recipient"))],
    )
    .await;
    assert_eq!(
        dry["isError"], true,
        "dryRun must refuse source-hidden data: {dry}"
    );
    assert_eq!(tool_error(&dry), "forbidden", "{dry}");

    let commit = tool(
        &s.app,
        "merge_branch",
        json!({
            "dataset": "asym",
            "source": "scratch-secret",
            "target": "main",
            "dryRun": false,
            "expect": {"source": src_head, "target": main_head}
        }),
        &[("authorization", &b("recipient"))],
    )
    .await;
    assert_eq!(
        commit["isError"], true,
        "commit must refuse source-hidden data: {commit}"
    );
    assert_eq!(tool_error(&commit), "forbidden", "{commit}");
    assert_eq!(ds.store.head_commit().seq, main_head);

    // Positive control: a branch modifying only g_pub CAN be merged by recipient.
    let created_pub = tool(
        &s.app,
        "create_branch",
        json!({"dataset": "asym", "name": "scratch-pub"}),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(created_pub["isError"], false, "{created_pub}");
    let wrote_pub = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "asym",
            "branch": "scratch-pub",
            "update": format!("INSERT DATA {{ GRAPH <{g_pub}> {{ <urn:x:s> <urn:x:p> \"public\" }} }}")
        }),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(wrote_pub["isError"], false, "{wrote_pub}");
    let handed_pub = tool(
        &s.app,
        "handoff_branch",
        json!({"dataset": "asym", "name": "scratch-pub", "to": ["user:recipient"]}),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(handed_pub["isError"], false, "{handed_pub}");
    let ok_dry = tool(
        &s.app,
        "merge_branch",
        json!({"dataset": "asym", "source": "scratch-pub", "target": "main", "dryRun": true}),
        &[("authorization", &b("recipient"))],
    )
    .await;
    assert_eq!(ok_dry["isError"], false, "{ok_dry}");
    let ok_merge = tool(
        &s.app,
        "merge_branch",
        json!({
            "dataset": "asym",
            "source": "scratch-pub",
            "target": "main",
            "dryRun": false,
            "expect": ok_dry["structuredContent"]["expect"]
        }),
        &[("authorization", &b("recipient"))],
    )
    .await;
    assert_eq!(ok_merge["isError"], false, "{ok_merge}");
    assert_eq!(
        ok_merge["structuredContent"]["committed"], true,
        "{ok_merge}"
    );
}

/// P1-3 + P2-8: concurrent handoff revocation before merge publication refuses the merge
/// without touching main, and both HTTP PATCH and MCP `handoff_branch` enforce canonical
/// principal IDs, deduplication, and the 16-recipient limit.
#[tokio::test(flavor = "multi_thread")]
async fn demo21_r1_p1_3_p2_8_revocation_and_handoff_validation() {
    let hash = |u: &str| hash_password_with(&format!("{u}-pw"), 8, 1, 1).unwrap();
    let g_pub = "urn:x-sparkles:rev:public";
    let s = build(Fixture {
        mcp: Some(vec!["--mcp-allow-update"]),
        extra: format!(
            r#"
[[users]]
name = "creator"
password = "{creator}"
datasets = {{ "rev" = "admin" }}

[[users]]
name = "reviewer"
password = "{reviewer}"
[[users.grants]]
dataset = "rev"
level = "write"
graphs = ["{g_pub}"]
"#,
            creator = hash("creator"),
            reviewer = hash("reviewer"),
        ),
        ..Default::default()
    });
    let ds = s.state.attach("rev", DbType::Persistent, None).unwrap();

    let created = tool(
        &s.app,
        "create_branch",
        json!({"dataset": "rev", "name": "scratch-rev"}),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(created["isError"], false, "{created}");
    let wrote = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "rev",
            "branch": "scratch-rev",
            "update": format!("INSERT DATA {{ GRAPH <{g_pub}> {{ <urn:x:a> <urn:x:b> \"v1\" }} }}")
        }),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(wrote["isError"], false, "{wrote}");

    // P2-8: test invalid, duplicate, and over-limit entries on both MCP and HTTP PATCH.
    for bad in ["", "unqualified", "user:", "user:   ", "badkind:alice"] {
        let mcp_bad = tool(
            &s.app,
            "handoff_branch",
            json!({"dataset": "rev", "name": "scratch-rev", "to": [bad]}),
            &[("authorization", &b("creator"))],
        )
        .await;
        assert_eq!(
            mcp_bad["isError"], true,
            "MCP must reject {bad:?}: {mcp_bad}"
        );
        let http_bad = http_json(
            &s,
            "PATCH",
            "/api/v1/datasets/rev/branches/scratch-rev",
            "creator",
            Some(&json!({"sharedWith": [bad]})),
        )
        .await;
        assert_eq!(
            http_bad.status,
            StatusCode::BAD_REQUEST,
            "HTTP PATCH must reject {bad:?}: {}",
            http_bad.text()
        );
    }
    let over_limit: Vec<String> = (0..17).map(|i| format!("user:r{i}")).collect();
    let mcp_over = tool(
        &s.app,
        "handoff_branch",
        json!({"dataset": "rev", "name": "scratch-rev", "to": over_limit}),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(mcp_over["isError"], true, "{mcp_over}");
    let http_over = http_json(
        &s,
        "PATCH",
        "/api/v1/datasets/rev/branches/scratch-rev",
        "creator",
        Some(&json!({"sharedWith": over_limit})),
    )
    .await;
    assert_eq!(
        http_over.status,
        StatusCode::BAD_REQUEST,
        "{}",
        http_over.text()
    );

    // HTTP PATCH deduplicates and persists canonical principal IDs; non-creator is refused.
    let http_denied = http_json(
        &s,
        "PATCH",
        "/api/v1/datasets/rev/branches/scratch-rev",
        "reviewer",
        Some(&json!({"sharedWith": ["user:reviewer"]})),
    )
    .await;
    assert_eq!(
        http_denied.status,
        StatusCode::FORBIDDEN,
        "{}",
        http_denied.text()
    );

    let http_ok = http_json(
        &s,
        "PATCH",
        "/api/v1/datasets/rev/branches/scratch-rev",
        "creator",
        Some(&json!({"sharedWith": ["user:reviewer", " user:reviewer "]})),
    )
    .await;
    assert_eq!(http_ok.status, StatusCode::OK, "{}", http_ok.text());
    assert_eq!(
        http_ok.json()["scratch"]["sharedWith"],
        json!(["user:reviewer"])
    );

    // P1-3 / r2 P1.2 (Side A): preview succeeds, then creator revokes handoff right
    // BEFORE `metadata_publish_gate.read()` -> merge refuses and leaves main unchanged.
    let preview = tool(
        &s.app,
        "merge_branch",
        json!({"dataset": "rev", "source": "scratch-rev", "dryRun": true}),
        &[("authorization", &b("reviewer"))],
    )
    .await;
    assert_eq!(preview["isError"], false, "{preview}");
    let head_before = ds.store.head_commit().seq;
    let src_id = ds.store.branch_info("scratch-rev").unwrap().id;

    let revoker_handle: std::sync::Arc<parking_lot::Mutex<Option<std::thread::JoinHandle<()>>>> =
        std::sync::Arc::new(parking_lot::Mutex::new(None));
    {
        let handle_slot = revoker_handle.clone();
        let ds_for_hook = ds.clone();
        ds.store.set_failpoint(
            "before-publish-gate",
            Some(std::sync::Arc::new(move |_| {
                ds_for_hook.store.set_failpoint("before-publish-gate", None);
                let ds_rev = ds_for_hook.clone();
                let h = std::thread::spawn(move || {
                    ds_rev
                        .store
                        .update_branch_scratch_id("scratch-rev", src_id, None, |sc| {
                            if let Some(s) = sc.as_mut() {
                                s.shared_with.clear();
                            }
                            Ok(())
                        })
                        .unwrap();
                });
                *handle_slot.lock() = Some(h);
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while ds_for_hook
                    .store
                    .branch_scratch_by_id(src_id)
                    .unwrap()
                    .flatten()
                    .is_some_and(|s| !s.shared_with.is_empty())
                {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for concurrent handoff revocation before publish gate"
                    );
                    std::thread::yield_now();
                }
            })),
        );
    }
    let merge_res = tool(
        &s.app,
        "merge_branch",
        json!({
            "dataset": "rev",
            "source": "scratch-rev",
            "dryRun": false,
            "expect": preview["structuredContent"]["expect"]
        }),
        &[("authorization", &b("reviewer"))],
    )
    .await;
    ds.store.set_failpoint("before-publish-gate", None);
    if let Some(h) = revoker_handle.lock().take() {
        h.join().expect("revoker thread should finish cleanly");
    }

    assert_eq!(
        merge_res["isError"], true,
        "revoked handoff before publish gate must refuse merge: {merge_res}"
    );
    assert_eq!(tool_error(&merge_res), "forbidden", "{merge_res}");
    assert_eq!(
        ds.store.head_commit().seq,
        head_before,
        "revoked merge must leave main unchanged"
    );

    // Re-grant handoff and test r2 P1.2:
    // (1) Dry-run preview must also run `before_publish` and refuse after revocation.
    ds.store
        .update_branch_scratch_id("scratch-rev", src_id, None, |sc| {
            if let Some(s) = sc.as_mut() {
                s.shared_with = vec!["user:reviewer".into()];
            }
            Ok(())
        })
        .unwrap();
    {
        let ds_for_hook = ds.clone();
        let handle = Arc::new(parking_lot::Mutex::new(
            Option::<std::thread::JoinHandle<()>>::None,
        ));
        let handle_hook = handle.clone();
        ds.store.set_failpoint(
            "before-publish-gate",
            Some(std::sync::Arc::new(move |_| {
                ds_for_hook.store.set_failpoint("before-publish-gate", None);
                let ds_rev = ds_for_hook.clone();
                let h = std::thread::spawn(move || {
                    ds_rev
                        .store
                        .update_branch_scratch_id("scratch-rev", src_id, None, |sc| {
                            if let Some(s) = sc.as_mut() {
                                s.shared_with.clear();
                            }
                            Ok(())
                        })
                        .unwrap();
                });
                *handle_hook.lock() = Some(h);
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while ds_for_hook
                    .store
                    .branch_scratch_by_id(src_id)
                    .unwrap()
                    .flatten()
                    .is_some_and(|s| !s.shared_with.is_empty())
                {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for dry-run revocation before publish gate"
                    );
                    std::thread::yield_now();
                }
            })),
        );
        let dry_revoked = tool(
            &s.app,
            "merge_branch",
            json!({"dataset": "rev", "source": "scratch-rev", "dryRun": true}),
            &[("authorization", &b("reviewer"))],
        )
        .await;
        ds.store.set_failpoint("before-publish-gate", None);
        if let Some(h) = handle.lock().take() {
            h.join().expect("dry-run revoker thread should finish");
        }
        assert_eq!(
            dry_revoked["isError"], true,
            "dry-run preview must refuse after revocation: {dry_revoked}"
        );
        assert_eq!(tool_error(&dry_revoked), "forbidden", "{dry_revoked}");
    }

    // (2) Rename after capture (to a name the recipient cannot read) must refuse BOTH
    // dry-run preview and live commit because `before_publish` binds live name + UUID.
    ds.store
        .update_branch_scratch_id("scratch-rev", src_id, None, |sc| {
            if let Some(s) = sc.as_mut() {
                s.shared_with = vec!["user:reviewer".into()];
            }
            Ok(())
        })
        .unwrap();
    for dry in [true, false] {
        let ds_for_hook = ds.clone();
        let handle = Arc::new(parking_lot::Mutex::new(
            Option::<std::thread::JoinHandle<()>>::None,
        ));
        let handle_hook = handle.clone();
        ds.store.set_failpoint(
            "before-publish-gate",
            Some(std::sync::Arc::new(move |_| {
                ds_for_hook.store.set_failpoint("before-publish-gate", None);
                let ds_ren = ds_for_hook.clone();
                let h = std::thread::spawn(move || {
                    ds_ren
                        .store
                        .rename_branch_id("scratch-rev", src_id, "renamed-secret")
                        .unwrap();
                });
                *handle_hook.lock() = Some(h);
                let deadline = std::time::Instant::now() + Duration::from_secs(5);
                while ds_for_hook
                    .store
                    .branch_name_and_scratch_by_id(src_id)
                    .unwrap()
                    .is_some_and(|(n, _)| n == "scratch-rev")
                {
                    assert!(
                        std::time::Instant::now() < deadline,
                        "timed out waiting for rename before publish gate"
                    );
                    std::thread::yield_now();
                }
            })),
        );
        let mut args = json!({"dataset": "rev", "source": "scratch-rev", "dryRun": dry});
        if !dry {
            args["expect"] = preview["structuredContent"]["expect"].clone();
        }
        let renamed_res = tool(
            &s.app,
            "merge_branch",
            args,
            &[("authorization", &b("reviewer"))],
        )
        .await;
        ds.store.set_failpoint("before-publish-gate", None);
        if let Some(h) = handle.lock().take() {
            h.join().expect("renamer thread should finish");
        }
        assert_eq!(
            renamed_res["isError"], true,
            "renamed source UUID (dryRun={dry}) must refuse merge: {renamed_res}"
        );
        assert_eq!(
            ds.store.head_commit().seq,
            head_before,
            "renamed source must not advance main"
        );
        // Restore original name for next check.
        ds.store
            .rename_branch_id("renamed-secret", src_id, "scratch-rev")
            .unwrap();
    }

    // (3) r2 P1.2 & r3 P3.3 (Side B): revocation arriving AFTER the publish hook enters
    // `metadata_publish_gate.read()` and checks membership MUST block before entering
    // the table-save path (`update_branch_scratch_id` closure) until the merge passes its
    // durable WAL commit point (`merge-recorded` and `group-written`) and releases
    // `metadata_publish_gate.read()`. On the persistent solo WAL path (`drive_sealed`),
    // `solo_fences` drops right after `write_prefix` and before `publish_group_prefix`
    // appends to the in-memory commit catalog and swaps `current`, so observing the
    // commit catalog inside the table-save closure would race with post-gate publication.
    let entered_table_save = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let merge_recorded = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let wal_written = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen_durable_in_save = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let mr = merge_recorded.clone();
        ds.store.set_failpoint(
            "merge-recorded",
            Some(std::sync::Arc::new(move |_| {
                mr.store(true, std::sync::atomic::Ordering::Release);
            })),
        );
        let ww = wal_written.clone();
        ds.store.set_failpoint(
            "group-written",
            Some(std::sync::Arc::new(move |_| {
                ww.store(true, std::sync::atomic::Ordering::Release);
            })),
        );
    }
    let side_b_handle: std::sync::Arc<parking_lot::Mutex<Option<std::thread::JoinHandle<()>>>> =
        std::sync::Arc::new(parking_lot::Mutex::new(None));
    let _merge_hook_guard = {
        let ds_for_hook = ds.clone();
        let entered_hook = entered_table_save.clone();
        let mr_hook = merge_recorded.clone();
        let ww_hook = wal_written.clone();
        let durable_hook = seen_durable_in_save.clone();
        let handle_slot = side_b_handle.clone();
        crate::mcp::branches::install_before_merge_publish(
            ds.store.owner_dataset_id(),
            src_id,
            move |_, sid| {
                let (started_tx, started_rx) = std::sync::mpsc::channel();
                let ds_rev = ds_for_hook.clone();
                let entered = entered_hook.clone();
                let mr = mr_hook.clone();
                let ww = ww_hook.clone();
                let durable_out = durable_hook.clone();
                let h = std::thread::spawn(move || {
                    let _ = started_tx.send(());
                    ds_rev
                        .store
                        .update_branch_scratch_id("scratch-rev", sid, None, |sc| {
                            // Runs strictly AFTER `metadata_publish_gate.write()` is acquired
                            // and BEFORE `branch_info` readback. Both `merge-recorded` and
                            // `group-written` fire strictly before `drive_sealed` drops
                            // `metadata_publish_gate.read()`, proving the merge is already
                            // durable on disk without racing with post-gate catalog/snapshot
                            // publication.
                            if mr.load(std::sync::atomic::Ordering::Acquire)
                                && ww.load(std::sync::atomic::Ordering::Acquire)
                            {
                                durable_out.store(true, std::sync::atomic::Ordering::Release);
                            }
                            entered.store(true, std::sync::atomic::Ordering::Release);
                            if let Some(s) = sc.as_mut() {
                                s.shared_with.clear();
                            }
                            Ok(())
                        })
                        .unwrap();
                });
                *handle_slot.lock() = Some(h);
                started_rx
                    .recv_timeout(Duration::from_secs(5))
                    .expect("revoker thread should start");
                // Give the revoker thread time to hit `metadata_publish_gate.write()`.
                // It MUST NOT enter the table-save closure or clear `shared_with` while
                // the merge holds `metadata_publish_gate.read()`.
                std::thread::sleep(std::time::Duration::from_millis(50));
                assert!(
                    !entered_hook.load(std::sync::atomic::Ordering::Acquire),
                    "concurrent revocation must block on metadata_publish_gate before entering table save"
                );
                let live_scratch = ds_for_hook
                    .store
                    .branch_name_and_scratch_by_id(sid)
                    .unwrap()
                    .and_then(|(_, sc)| sc)
                    .expect("scratch mark must still exist");
                assert!(
                    live_scratch.allows_participant("user:reviewer"),
                    "sharedWith must remain intact in branch table until merge publishes"
                );
            },
        )
    };
    let side_b_res = tool(
        &s.app,
        "merge_branch",
        json!({
            "dataset": "rev",
            "source": "scratch-rev",
            "dryRun": false,
            "expect": preview["structuredContent"]["expect"]
        }),
        &[("authorization", &b("reviewer"))],
    )
    .await;
    drop(_merge_hook_guard);
    ds.store.set_failpoint("merge-recorded", None);
    ds.store.set_failpoint("group-written", None);
    if let Some(h) = side_b_handle.lock().take() {
        h.join().expect("side B revoker thread should finish");
    }
    assert_eq!(
        side_b_res["isError"], false,
        "merge that entered publish gate before revocation must commit cleanly: {side_b_res}"
    );
    assert!(
        entered_table_save.load(std::sync::atomic::Ordering::Acquire),
        "revoker must enter table save once merge releases publish gate"
    );
    assert!(
        seen_durable_in_save.load(std::sync::atomic::Ordering::Acquire),
        "merge must reach its durable commit point before revoker enters table save"
    );
    assert_eq!(
        ds.store.head_commit().seq,
        head_before + 1,
        "committed merge must advance main head"
    );
    assert!(
        ds.store.commit(head_before + 1).is_some(),
        "commit catalog must contain committed merge head once merge finishes"
    );
}

/// P1-4 + P2-3 + P2-4 + P3-1 + P3-2:
/// - Stored-query eligibility excludes `NOW()`, parameterized queries, and updates from
///   listing, reading, watching, and completion; hidden-only commits emit zero notifications.
/// - Subscription URI bounds and deduplication are enforced.
/// - Restricted callers with evidence visibility receive graph edits beyond row 64 and
///   entity predicate-position edits while hidden-only edits stay silent.
/// - Graph template completion returns `"default"` (when readable) and percent-encoded IRIs.
/// - Restricted callers never see the unfiltered `commit` field in resource reads.
#[tokio::test(flavor = "multi_thread")]
async fn demo21_r1_p1_4_p2_3_p2_4_p3_1_p3_2_resources_notify_and_completion() {
    let s = demo_server(vec!["--mcp-allow-update"]);
    configure_evidence_from_manifest(&s).await;

    // P2-3: verify subscription URI bounds and deduplication.
    let too_many: Vec<String> = (0..=crate::mcp::notify::MAX_WATCH_URIS)
        .map(|i| format!("sparkles://{DS}/graphs/urn%3Ax%3A{i}"))
        .collect();
    assert!(crate::mcp::notify::validate_watch_uris(&too_many).is_err());
    let too_long = vec![format!("sparkles://{DS}/graphs/{}", "a".repeat(2100))];
    assert!(crate::mcp::notify::validate_watch_uris(&too_long).is_err());
    let deduped = crate::mcp::notify::validate_watch_uris(&[
        format!("sparkles://{DS}/prefixes"),
        format!("sparkles://{DS}/schema"),
        format!("sparkles://{DS}/prefixes"),
    ])
    .unwrap();
    assert_eq!(deduped.len(), 2);

    // Register 4 stored operations: deterministic unordered SELECT, NOW() SELECT,
    // parameterized SELECT, and stored UPDATE.
    for (qname, body) in [
        (
            "unordered_services",
            json!({
                "description": "Unordered deterministic services query",
                "query": format!("SELECT ?s WHERE {{ GRAPH <{G_ENTITIES}> {{ ?s a <urn:x-sparkles:demo:agent-memory:vocab#Service> }} }}")
            }),
        ),
        (
            "nondet_now",
            json!({
                "description": "Nondeterministic NOW() query",
                "query": "SELECT (NOW() AS ?t) WHERE { }"
            }),
        ),
        (
            "param_svc",
            json!({
                "description": "Parameterized query",
                "query": format!("SELECT ?p ?o WHERE {{ GRAPH <{G_ENTITIES}> {{ ?svc ?p ?o }} }}"),
                "parameters": {"svc": {"type": "iri", "required": true}}
            }),
        ),
        (
            "stored_upd",
            json!({
                "kind": "update",
                "description": "Stored update",
                "query": format!("INSERT DATA {{ GRAPH <{G_ENTITIES}> {{ <urn:x:u> <urn:x:p> \"1\" }} }}")
            }),
        ),
    ] {
        let r = http_json(
            &s,
            "PUT",
            &format!("/api/v1/datasets/{DS}/stored-queries/{qname}"),
            "reviewer-claire",
            Some(&body),
        )
        .await;
        assert!(
            r.status == StatusCode::OK || r.status == StatusCode::CREATED,
            "{qname}: {}",
            r.text()
        );
    }

    // P1-4 & P3-1: NOW(), parameterized, and update definitions are excluded from
    // `resources/read` and `completion/complete` for `queries/{query}/results`.
    for bad_q in ["nondet_now", "param_svc", "stored_upd"] {
        let r = modern(
            &s.app,
            "resources/read",
            json!({"uri": format!("sparkles://{DS}/queries/{bad_q}/results")}),
            &[("authorization", &b("reviewer-claire"))],
        )
        .await;
        assert!(
            r.rpc().get("error").is_some(),
            "ineligible stored query {bad_q} must be refused on results read: {}",
            r.body
        );
    }
    let comp_qr = modern(
        &s.app,
        "completion/complete",
        json!({
            "ref": {"type": "ref/resource", "uri": "sparkles://{dataset}/queries/{query}/results"},
            "argument": {"name": "query", "value": ""},
            "context": {"arguments": {"dataset": DS}}
        }),
        &[("authorization", &b("reviewer-claire"))],
    )
    .await;
    let comp_qr_rpc = comp_qr.rpc();
    let qr_vals: Vec<&str> = comp_qr_rpc["result"]["completion"]["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(qr_vals.contains(&"unordered_services"), "{qr_vals:?}");
    for excluded in ["nondet_now", "param_svc", "stored_upd"] {
        assert!(
            !qr_vals.contains(&excluded),
            "{excluded} must not appear in results completion: {qr_vals:?}"
        );
    }

    // P3-1: Graph template completion returns `"default"` (when readable) and percent-encoded IRIs.
    let comp_g = modern(
        &s.app,
        "completion/complete",
        json!({
            "ref": {"type": "ref/resource", "uri": "sparkles://{dataset}/graphs/{graph}"},
            "argument": {"name": "graph", "value": ""},
            "context": {"arguments": {"dataset": DS}}
        }),
        &[("authorization", &b("reviewer-claire"))],
    )
    .await;
    let comp_g_rpc = comp_g.rpc();
    let g_vals: Vec<&str> = comp_g_rpc["result"]["completion"]["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert!(g_vals.contains(&"default"), "{g_vals:?}");
    assert!(
        g_vals.contains(&pct_encode(G_ENTITIES).as_str()),
        "graph template completion must percent-encode named graph IRIs: {g_vals:?}"
    );

    // P2-4: Insert 70 triples into G_ENTITIES (past the old 64-row sample) before watching.
    let mut bulk = String::from("INSERT DATA { GRAPH <");
    bulk.push_str(G_ENTITIES);
    bulk.push_str("> { ");
    for i in 0..70 {
        bulk.push_str(&format!("<urn:x:zitem:{i:03}> <urn:x:val> \"{i}\" . "));
    }
    bulk.push_str("} }");
    let _ = mcp_ok(
        &s,
        "reviewer-claire",
        "sparql_update",
        json!({"update": bulk}),
    )
    .await;

    let entities_graph_uri = format!("sparkles://{DS}/graphs/{}", pct_encode(G_ENTITIES));
    let pred_iri = "urn:x-sparkles:pred-probe";
    let pred_entity_uri = format!("sparkles://{DS}/entities/{}", pct_encode(pred_iri));
    let qr_uri = format!("sparkles://{DS}/queries/unordered_services/results");

    // P3-2: Restricted caller reads graph, entity (hidden vs missing), and query results
    // BEFORE a hidden-only commit -> no `"commit"` field present!
    let read_res = |uri: &str| {
        let app = s.app.clone();
        let uri = uri.to_string();
        async move {
            let r = modern(
                &app,
                "resources/read",
                json!({"uri": uri}),
                &[("authorization", &b("public-agent"))],
            )
            .await;
            serde_json::from_str::<J>(r.rpc()["result"]["contents"][0]["text"].as_str().unwrap())
                .unwrap()
        }
    };
    let g_before = read_res(&entities_graph_uri).await;
    let qr_before = read_res(&qr_uri).await;
    assert!(
        g_before.get("commit").is_none(),
        "restricted graph read must omit commit: {g_before}"
    );
    assert!(
        qr_before.get("commit").is_none(),
        "restricted query result must omit commit: {qr_before}"
    );

    // Start admitted watcher for restricted `public-agent` (subject to evidence visibility!).
    let mcp_srv = McpServer::new(
        s.state.clone(),
        McpConfig {
            allow_update: true,
            watch_interval: Duration::from_millis(20),
            ..McpConfig::default()
        },
    );
    let auth = s.state.auth.as_ref().unwrap();
    let pub_grants = auth
        .policy()
        .identity_grants(&Identity {
            kind: AuthKind::User,
            name: "public-agent".to_string(),
            display_name: None,
            groups: Vec::new(),
        })
        .unwrap();
    let pub_p = Principal::new(
        AuthKind::User,
        "public-agent",
        Scheme::Basic,
        Access::of(pub_grants),
    );
    let mut watcher = mcp_srv
        .watcher_async(
            pub_p,
            Watch {
                tools: false,
                resources: false,
                uris: vec![
                    entities_graph_uri.clone(),
                    pred_entity_uri.clone(),
                    qr_uri.clone(),
                ],
            },
        )
        .await
        .expect("admitted watcher");

    // Hidden-only commit (in G_PROPOSALS_RES, via C25 claims):
    // must NOT trigger ANY notification (graph, entity, or stored query) AND restricted
    // resource reads before/after must be identical!
    let replay: J = serde_json::from_str(REPLAY_JSON).unwrap();
    let sec_req = &replay["scenarios"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["id"] == "auth-hidden-vs-missing-equivalence")
        .unwrap()["liveAuthenticatedSetup"]["request"];
    let sec_mint = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/claims"),
        "security-reviewer",
        Some(sec_req),
    )
    .await;
    assert_eq!(sec_mint.status, StatusCode::OK, "{}", sec_mint.text());

    let leaked = tokio::time::timeout(Duration::from_millis(200), watcher.next()).await;
    assert!(
        leaked.is_err(),
        "hidden-only commit must not notify graph, entity, or stored-query watchers: {leaked:?}"
    );
    let g_after = read_res(&entities_graph_uri).await;
    let qr_after = read_res(&qr_uri).await;
    assert!(
        qr_before.get("elapsedMs").is_none() && qr_after.get("elapsedMs").is_none(),
        "stored-query resources must omit elapsedMs before rendering: {qr_before} / {qr_after}"
    );
    assert_eq!(
        g_before, g_after,
        "restricted graph read must be unchanged after hidden commit"
    );
    assert_eq!(
        qr_before.to_string(),
        qr_after.to_string(),
        "restricted query read must be byte-identical after hidden commit without stripping fields"
    );

    // Hidden-only entity vs missing entity equivalence (no `commit`, identical structure).
    let minted_iri = record_by_key(&sec_mint.json(), "c-security-escalation")["iri"]
        .as_str()
        .unwrap()
        .to_string();
    let mut hidden_ent = read_res(&format!(
        "sparkles://{DS}/entities/{}",
        pct_encode(&minted_iri)
    ))
    .await;
    let mut missing_ent = read_res(&format!(
        "sparkles://{DS}/entities/{}",
        pct_encode("urn:uuid:00000000-2100-4a10-8000-999999999999")
    ))
    .await;
    assert!(hidden_ent.get("commit").is_none() && missing_ent.get("commit").is_none());
    assert_eq!(hidden_ent["exists"], false);
    hidden_ent.as_object_mut().unwrap().remove("iri");
    missing_ent.as_object_mut().unwrap().remove("iri");
    assert_eq!(hidden_ent, missing_ent);

    // P2-4: Equal-count edit at triple #69 (beyond row 64!) MUST fire for `entities_graph_uri`!
    let _ = mcp_ok(
        &s,
        "reviewer-claire",
        "sparql_update",
        json!({
            "update": format!(
                "DELETE DATA {{ GRAPH <{G_ENTITIES}> {{ <urn:x:zitem:069> <urn:x:val> \"69\" }} }} ; \
                 INSERT DATA {{ GRAPH <{G_ENTITIES}> {{ <urn:x:zitem:069> <urn:x:val> \"69-edited\" }} }}"
            )
        }),
    )
    .await;
    let ev = tokio::time::timeout(Duration::from_secs(5), watcher.next())
        .await
        .expect("restricted caller must receive graph edit past row 64");
    assert_eq!(ev, Change::Updated(entities_graph_uri.clone()));

    // P2-4: Predicate-position edit on `pred_iri` MUST fire for `pred_entity_uri`!
    let _ = mcp_ok(
        &s,
        "reviewer-claire",
        "sparql_update",
        json!({
            "update": format!(
                "INSERT DATA {{ GRAPH <{G_ENTITIES}> {{ <urn:x:s-pred> <{pred_iri}> \"ok\" }} }}"
            )
        }),
    )
    .await;
    let mut saw_pred = false;
    for _ in 0..3 {
        if let Ok(Change::Updated(u)) =
            tokio::time::timeout(Duration::from_secs(3), watcher.next()).await
        {
            if u == pred_entity_uri {
                saw_pred = true;
                break;
            }
        } else {
            break;
        }
    }
    assert!(
        saw_pred,
        "restricted caller must receive entity predicate-position edit"
    );
}

/// P2-1 + P2-2:
/// - First dry run uses the eventual review branch's access view, not `main`'s.
/// - Invalid or unauthorized writes do not allocate the queue branch or touch the inbox.
/// - Occupied non-queue branch at the review branch name is refused without writing.
/// - Role-based `sparqlUpdates: "review"` isolates two principals onto distinct branches.
#[tokio::test(flavor = "multi_thread")]
async fn demo21_r1_p2_1_p2_2_approval_queue_dry_run_validation_and_role_isolation() {
    let hash = |u: &str| hash_password_with(&format!("{u}-pw"), 8, 1, 1).unwrap();
    let g_main_only = "urn:x-sparkles:qtest:main-only";
    let g_queue_only = "urn:x-sparkles:qtest:queue-only";
    let s = build(Fixture {
        mcp: Some(vec!["--mcp-allow-update"]),
        extra: format!(
            r#"
[roles.writers]
[[roles.writers.grants]]
dataset = "qds"
branches = ["main", "proposals.writers.*"]
level = "write"

[[users]]
name = "admin"
password = "{admin}"
datasets = {{ "qds" = "admin" }}

[[users]]
name = "worker-a"
password = "{worker_a}"
[[users.grants]]
dataset = "qds"
branches = ["main"]
level = "write"
graphs = ["{g_main_only}"]
[[users.grants]]
dataset = "qds"
branches = ["proposals.worker-a.*"]
level = "write"
graphs = ["{g_queue_only}"]

[[users]]
name = "role-w1"
password = "{w1}"
roles = ["writers"]

[[users]]
name = "role-w2"
password = "{w2}"
roles = ["writers"]
"#,
            admin = hash("admin"),
            worker_a = hash("worker-a"),
            w1 = hash("role-w1"),
            w2 = hash("role-w2"),
        ),
        ..Default::default()
    });
    let ds = s.state.attach("qds", DbType::Persistent, None).unwrap();

    let put = http_json(
        &s,
        "PUT",
        "/api/v1/datasets/qds/settings/memory",
        "admin",
        Some(&json!({
            "agents": {
                "worker-a": {"sparqlUpdates": "review"},
                "writers": {"sparqlUpdates": "review"}
            }
        })),
    )
    .await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text());

    // P2-1: First dry run writing to `g_main_only` (allowed on main, forbidden on queue)
    // MUST be refused, proving the dry run evaluates under the queue's access view!
    let dry_main_only = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "qds",
            "dryRun": true,
            "update": format!("INSERT DATA {{ GRAPH <{g_main_only}> {{ <urn:x:a> <urn:x:b> \"no\" }} }}")
        }),
        &[("authorization", &b("worker-a"))],
    )
    .await;
    assert_eq!(
        dry_main_only["isError"], true,
        "first dry run must use queue grants, not main's: {dry_main_only}"
    );
    assert!(ds.store.branch_info("proposals.worker-a.updates").is_err());

    // First dry run writing to `g_queue_only` (forbidden on main, allowed on queue) MUST succeed
    // without creating `proposals.worker-a.updates`!
    let dry_queue_only = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "qds",
            "dryRun": true,
            "update": format!("INSERT DATA {{ GRAPH <{g_queue_only}> {{ <urn:x:a> <urn:x:b> \"yes\" }} }}")
        }),
        &[("authorization", &b("worker-a"))],
    )
    .await;
    assert_eq!(dry_queue_only["isError"], false, "{dry_queue_only}");
    assert_eq!(
        dry_queue_only["structuredContent"]["reviewBranch"],
        "proposals.worker-a.updates"
    );
    assert!(ds.store.branch_info("proposals.worker-a.updates").is_err());

    // Invalid SPARQL syntax or unauthorized write with dryRun=false must NOT allocate the queue.
    for bad_update in [
        "NOT VALID SPARQL".to_string(),
        format!("INSERT DATA {{ GRAPH <{g_main_only}> {{ <urn:x:a> <urn:x:b> \"no\" }} }}"),
    ] {
        let fail = tool(
            &s.app,
            "sparql_update",
            json!({"dataset": "qds", "update": bad_update}),
            &[("authorization", &b("worker-a"))],
        )
        .await;
        assert_eq!(fail["isError"], true, "{fail}");
        assert!(
            ds.store.branch_info("proposals.worker-a.updates").is_err(),
            "failed write must not leave an allocated queue branch"
        );
    }

    // P2-2: Pre-occupy `proposals.worker-a.updates` with an ordinary non-scratch branch ->
    // `worker-a`'s update must be refused with `branch-exists` without writing!
    let occ = http_json(
        &s,
        "POST",
        "/api/v1/datasets/qds/branches",
        "admin",
        Some(&json!({"name": "proposals.worker-a.updates"})),
    )
    .await;
    assert_eq!(occ.status, StatusCode::CREATED, "{}", occ.text());
    let occupied_head = ds
        .store
        .branch_info("proposals.worker-a.updates")
        .unwrap()
        .head
        .unwrap()
        .seq;
    let refused_occ = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "qds",
            "update": format!("INSERT DATA {{ GRAPH <{g_queue_only}> {{ <urn:x:a> <urn:x:b> \"blocked\" }} }}")
        }),
        &[("authorization", &b("worker-a"))],
    )
    .await;
    assert_eq!(refused_occ["isError"], true, "{refused_occ}");
    assert_eq!(tool_error(&refused_occ), "branch-exists", "{refused_occ}");
    assert_eq!(
        ds.store
            .branch_info("proposals.worker-a.updates")
            .unwrap()
            .head
            .unwrap()
            .seq,
        occupied_head
    );

    // P2-2: Two principals matching role `writers` each receive their own isolated queue branch!
    let w1_out = tool(
        &s.app,
        "sparql_update",
        json!({"dataset": "qds", "update": "INSERT DATA { <urn:x:w1> <urn:x:p> \"1\" }"}),
        &[("authorization", &b("role-w1"))],
    )
    .await;
    assert_eq!(w1_out["isError"], false, "{w1_out}");
    let w2_out = tool(
        &s.app,
        "sparql_update",
        json!({"dataset": "qds", "update": "INSERT DATA { <urn:x:w2> <urn:x:p> \"2\" }"}),
        &[("authorization", &b("role-w2"))],
    )
    .await;
    assert_eq!(w2_out["isError"], false, "{w2_out}");
    let b1 = w1_out["structuredContent"]["reviewBranch"]
        .as_str()
        .unwrap();
    let b2 = w2_out["structuredContent"]["reviewBranch"]
        .as_str()
        .unwrap();
    assert_ne!(
        b1, b2,
        "two principals in one role must get distinct queue branches"
    );
    assert!(
        b1.starts_with("proposals.writers.") && b1.ends_with(".updates"),
        "{b1}"
    );
    assert!(
        b2.starts_with("proposals.writers.") && b2.ends_with(".updates"),
        "{b2}"
    );
    assert_eq!(
        ds.store.branch_info(b1).unwrap().scratch.unwrap().creator,
        "user:role-w1"
    );
    assert_eq!(
        ds.store.branch_info(b2).unwrap().scratch.unwrap().creator,
        "user:role-w2"
    );
}

/// P2-7: a read-only handoff recipient (without branch write/create access, and even under
/// `--mcp-profile explore` omitting `create_branch`) lists, reads, and watches
/// `sparkles://{ds}/branches`, while merge and delete remain gated by write grants.
#[tokio::test(flavor = "multi_thread")]
async fn demo21_r1_p2_7_readonly_recipient_uses_branches_resource() {
    let s = demo_server(vec!["--mcp-allow-update"]);
    let created = mcp_ok(
        &s,
        "agent-ingester",
        "create_branch",
        json!({"name": "ro-handoff-branch"}),
    )
    .await;
    assert_eq!(created["scratch"], true);

    // Start watcher for read-only `public-agent` on `sparkles://{DS}/branches` BEFORE handoff,
    // using `--mcp-profile explore` (which omits `create_branch` completely).
    let explore_srv = McpServer::new(
        s.state.clone(),
        McpConfig {
            profiles: vec!["explore".to_string()],
            watch_interval: Duration::from_millis(20),
            ..McpConfig::default()
        },
    );
    let auth = s.state.auth.as_ref().unwrap();
    let pub_grants = auth
        .policy()
        .identity_grants(&Identity {
            kind: AuthKind::User,
            name: "public-agent".to_string(),
            display_name: None,
            groups: Vec::new(),
        })
        .unwrap();
    let pub_p = Principal::new(
        AuthKind::User,
        "public-agent",
        Scheme::Basic,
        Access::of(pub_grants),
    );
    let branches_uri = format!("sparkles://{DS}/branches");
    let mut ro_watcher = explore_srv
        .watcher_async(
            pub_p.clone(),
            Watch {
                tools: false,
                resources: false,
                uris: vec![branches_uri.clone()],
            },
        )
        .await
        .expect("read-only watcher");

    // Hand off the scratch branch to read-only `user:public-agent`.
    let handed = mcp_ok(
        &s,
        "agent-ingester",
        "handoff_branch",
        json!({"name": "ro-handoff-branch", "to": ["user:public-agent"]}),
    )
    .await;
    assert_eq!(handed["sharedWith"], json!(["user:public-agent"]));

    // Read-only recipient receives the update notification even under `explore` profile!
    let ev = tokio::time::timeout(Duration::from_secs(5), ro_watcher.next())
        .await
        .expect("read-only recipient must receive branches update");
    assert_eq!(ev, Change::Updated(branches_uri.clone()));

    // Read-only recipient sees `sparkles://{DS}/branches` in `resources/list` and reads it.
    let listed = modern(
        &s.app,
        "resources/list",
        json!({}),
        &[("authorization", &b("public-agent"))],
    )
    .await;
    assert!(listed.body.contains(&branches_uri), "{}", listed.body);
    let read = modern(
        &s.app,
        "resources/read",
        json!({"uri": branches_uri}),
        &[("authorization", &b("public-agent"))],
    )
    .await;
    let body: J = serde_json::from_str(
        read.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    let entry = body["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["name"] == "ro-handoff-branch")
        .unwrap_or_else(|| panic!("handed-off branch missing for read-only recipient: {body}"));
    assert_eq!(entry["handedOff"], true, "{entry}");

    // Merge and delete remain refused for the read-only recipient.
    let merge_denied = mcp_call(
        &s,
        "public-agent",
        "merge_branch",
        json!({"source": "ro-handoff-branch", "dryRun": true}),
    )
    .await;
    assert_eq!(merge_denied["isError"], true, "{merge_denied}");
    assert_eq!(tool_error(&merge_denied), "forbidden", "{merge_denied}");
    let del_denied = mcp_call(
        &s,
        "public-agent",
        "delete_branch",
        json!({"name": "ro-handoff-branch"}),
    )
    .await;
    assert_eq!(del_denied["isError"], true, "{del_denied}");
    assert_eq!(tool_error(&del_denied), "forbidden", "{del_denied}");
}

/// r2 P1.1: HTTP publication to `main` propagates missing-source lookup failures rather
/// than continuing unbound, and requires a live bound source inside `before_publish` so
/// a source retired before publication is refused.
#[tokio::test]
async fn demo21_r3_p1_1_http_missing_and_retired_source_checks() {
    let s = demo_server(vec!["--mcp-allow-update", "--mcp-profile", "all"]);
    let ds = s.state.get(DS).unwrap();

    // Missing source on HTTP merge and cherry-pick must fail closed with 404 before
    // entering merge/cherry-pick execution.
    let missing_merge = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/merge"),
        "reviewer-claire",
        Some(&json!({"source": "does-not-exist", "target": "main"})),
    )
    .await;
    assert_eq!(
        missing_merge.status,
        StatusCode::NOT_FOUND,
        "missing merge source must return 404: {}",
        missing_merge.text()
    );
    let missing_cp = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/cherry-pick?source=does-not-exist&commit=1&branch=main"),
        "reviewer-claire",
        Some(&json!({})),
    )
    .await;
    assert_eq!(
        missing_cp.status,
        StatusCode::NOT_FOUND,
        "missing cherry-pick source must return 404: {}",
        missing_cp.text()
    );

    // Create a source branch with a commit and a child branch so deleting with
    // `reparent: true` retires the source branch right before publication.
    let src_info = ds
        .store
        .create_branch("retire-src", &Default::default())
        .unwrap();
    let src_ds = s.state.branch_dataset(&ds, "retire-src").unwrap();
    sparkles::sparql::update::update(
        &src_ds.store,
        "INSERT DATA { <urn:r3:p1_1> <urn:p> \"payload\" }",
        &Default::default(),
    )
    .unwrap();
    ds.store
        .create_branch(
            "retire-child",
            &sparkles::branch::BranchOptions {
                from: "retire-src".into(),
                ..Default::default()
            },
        )
        .unwrap();

    let head_before = ds.store.head_commit().seq;
    let ds_hook = ds.clone();
    ds.store.set_failpoint(
        "before-publish-gate",
        Some(Arc::new(move |_| {
            ds_hook.store.set_failpoint("before-publish-gate", None);
            ds_hook
                .dataset
                .delete_branch_with_id(
                    "retire-src",
                    src_info.id,
                    &sparkles::branch::DeleteOptions {
                        force: true,
                        reparent: true,
                        release_holds: false,
                    },
                )
                .unwrap();
        })),
    );
    let retired_merge = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/merge"),
        "reviewer-claire",
        Some(&json!({"source": "retire-src", "target": "main"})),
    )
    .await;
    ds.store.set_failpoint("before-publish-gate", None);
    assert_eq!(
        retired_merge.status,
        StatusCode::PRECONDITION_FAILED,
        "retired source before publish must fail closed with 412: {}",
        retired_merge.text()
    );
    assert_eq!(
        ds.store.head_commit().seq,
        head_before,
        "refused HTTP merge of retired source must leave main unchanged"
    );
}

/// r2 P1.3: When a newly created review-queue branch's first submission fails and runs
/// empty-branch cleanup, a concurrent second submission that commits on the queue branch
/// between the empty check and cleanup must NEVER be deleted.
#[tokio::test]
async fn demo21_r3_p1_3_failed_queue_submission_preserves_concurrent_commit() {
    let hash = |u: &str| hash_password_with(&format!("{u}-pw"), 8, 1, 1).unwrap();
    let s = build(Fixture {
        mcp: Some(vec!["--mcp-allow-update", "--mcp-profile", "all"]),
        extra: format!(
            r#"
[[users]]
name = "admin"
password = "{admin}"
datasets = {{ "qrace" = "admin" }}

[[users]]
name = "worker-race"
password = "{worker}"
[[users.grants]]
dataset = "qrace"
level = "write"
graphs = ["urn:g:allowed"]
branches = ["main", "proposals.worker-race.*"]
"#,
            admin = hash("admin"),
            worker = hash("worker-race"),
        ),
        ..Default::default()
    });
    let ds = s.state.attach("qrace", DbType::Persistent, None).unwrap();
    let put = http_json(
        &s,
        "PUT",
        "/api/v1/datasets/qrace/settings/memory",
        "admin",
        Some(&json!({
            "agents": { "worker-race": { "sparqlUpdates": "review" } }
        })),
    )
    .await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text());

    // Malformed RDF Patch must fail before allocating the review queue branch.
    let bad_patch = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "qrace",
            "patch": "A <urn:bad> .\n",
            "dryRun": false,
        }),
        &[("authorization", &b("worker-race"))],
    )
    .await;
    assert_eq!(bad_patch["isError"], true, "{bad_patch}");
    assert!(
        ds.store
            .branch_info("proposals.worker-race.updates")
            .is_err(),
        "syntax-invalid RDF Patch must not leave a queue branch behind"
    );

    // Install failpoint so right after cleanup samples `head == from.seq`, a second
    // submission commits a valid triple to `proposals.worker-race.updates`.
    let ds_hook = ds.clone();
    let st_hook = s.state.clone();
    ds.store.set_failpoint(
        "branch-delete-head-checked",
        Some(Arc::new(move |_| {
            ds_hook
                .store
                .set_failpoint("branch-delete-head-checked", None);
            let qds = st_hook
                .branch_dataset(&ds_hook, "proposals.worker-race.updates")
                .unwrap();
            sparkles::sparql::update::update(
                &qds.store,
                "INSERT DATA { GRAPH <urn:g:allowed> { <urn:second> <urn:p> \"kept\" } }",
                &Default::default(),
            )
            .unwrap();
        })),
    );

    // First submission targets a graph outside the caller's write grant -> creates the
    // queue branch, fails at graph write check, and invokes empty-branch cleanup.
    let failed_first = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "qrace",
            "update": "INSERT DATA { GRAPH <urn:g:forbidden> { <urn:first> <urn:p> \"denied\" } }",
            "dryRun": false,
        }),
        &[("authorization", &b("worker-race"))],
    )
    .await;
    ds.store.set_failpoint("branch-delete-head-checked", None);
    assert_eq!(failed_first["isError"], true, "{failed_first}");

    let surviving = ds
        .store
        .branch_info("proposals.worker-race.updates")
        .expect("cleanup must not delete queue branch after concurrent second commit");
    assert_eq!(surviving.ahead, 1);
    let qds = s
        .state
        .branch_dataset(&ds, "proposals.worker-race.updates")
        .unwrap();
    let res = sparkles::sparql::query(
        qds.store.snapshot(),
        "ASK { GRAPH <urn:g:allowed> { <urn:second> <urn:p> \"kept\" } }",
        &Default::default(),
    )
    .unwrap();
    assert!(
        res.boolean,
        "concurrent second submission's data must survive"
    );
}

/// r2 P2.1: Queue identity UUID is bound through execution and `before_publish` for both
/// `sparql_update` and `assert_facts`, and role-based queues always carry a full-ID hash
/// suffix so colliding normalized labels and cross-auth-kind labels get isolated queues.
#[tokio::test]
async fn demo21_r3_p2_1_queue_uuid_binding_and_colliding_role_slugs() {
    let hash = |u: &str| hash_password_with(&format!("{u}-pw"), 8, 1, 1).unwrap();
    let s = build(Fixture {
        mcp: Some(vec!["--mcp-allow-update", "--mcp-profile", "all"]),
        extra: format!(
            r#"
[roles.writers]
[[roles.writers.grants]]
dataset = "qiso"
level = "write"
branches = ["main", "proposals.writers.*"]

[[users]]
name = "qadmin"
password = "{admin}"
datasets = {{ "qiso" = "admin" }}

[[users]]
name = "alice@1"
password = "{a1}"
roles = ["writers"]

[[users]]
name = "alice-1"
password = "{a2}"
roles = ["writers"]

[[users]]
name = "bobq"
password = "{bobq}"
datasets = {{ "qiso" = "write" }}
"#,
            admin = hash("qadmin"),
            a1 = hash("alice@1"),
            a2 = hash("alice-1"),
            bobq = hash("bobq"),
        ),
        ..Default::default()
    });
    let ds = s.state.attach("qiso", DbType::Persistent, None).unwrap();
    let put = http_json(
        &s,
        "PUT",
        "/api/v1/datasets/qiso/settings/memory",
        "qadmin",
        Some(&json!({
            "agents": {
                "writers": { "sparqlUpdates": "review" },
                "bobq": { "sparqlUpdates": "review", "conversationFacts": "review" }
            }
        })),
    )
    .await;
    assert_eq!(put.status, StatusCode::OK, "{}", put.text());

    // 1. Colliding normalized labels ("alice@1" and "alice-1") both normalize to "alice-1"
    //    yet must receive distinct isolated queue branches under `proposals.writers.*`.
    let r1 = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "qiso",
            "update": "INSERT DATA { <urn:a1> <urn:p> 1 }",
            "dryRun": false,
        }),
        &[("authorization", &b("alice@1"))],
    )
    .await;
    assert_eq!(r1["isError"], false, "{r1}");
    let r2 = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "qiso",
            "update": "INSERT DATA { <urn:a2> <urn:p> 2 }",
            "dryRun": false,
        }),
        &[("authorization", &b("alice-1"))],
    )
    .await;
    assert_eq!(r2["isError"], false, "{r2}");
    let b1 = r1["structuredContent"]["reviewBranch"].as_str().unwrap();
    let b2 = r2["structuredContent"]["reviewBranch"].as_str().unwrap();
    assert_ne!(
        b1, b2,
        "colliding normalized labels must get distinct queues: {b1} vs {b2}"
    );
    assert!(b1.starts_with("proposals.writers.") && b1.ends_with(".updates"));
    assert!(b2.starts_with("proposals.writers.") && b2.ends_with(".updates"));

    // Also verify cross-auth-kind principals with identical user label ("shared") get
    // distinct role queue branch names via `plan_update_redirect`.
    let mcp = McpServer::new(s.state.clone(), McpConfig::default());
    let writer_grants = s
        .state
        .auth
        .as_ref()
        .unwrap()
        .policy()
        .identity_grants(&Identity {
            kind: AuthKind::User,
            name: "alice-1".into(),
            display_name: None,
            groups: Vec::new(),
        })
        .unwrap();
    let make_principal = |kind: AuthKind| {
        Principal::new(
            kind,
            "shared",
            Scheme::Bearer,
            Access::of(writer_grants.clone()),
        )
    };
    let make_call = |p: Principal| crate::mcp::Call {
        arrived: std::time::Instant::now(),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        request_id: "cross-kind".into(),
        principal: p,
        headers: None,
        held: None,
        grant: None,
        preparation: None,
        stored_writes: None,
    };
    let p_user = crate::mcp::memory::policy::plan_update_redirect(
        &mcp,
        &ds,
        &make_call(make_principal(AuthKind::User)),
    )
    .unwrap()
    .unwrap();
    let p_oidc = crate::mcp::memory::policy::plan_update_redirect(
        &mcp,
        &ds,
        &make_call(make_principal(AuthKind::Oidc)),
    )
    .unwrap()
    .unwrap();
    assert_ne!(
        p_user.branch, p_oidc.branch,
        "same label across auth kinds must get distinct role queues: {} vs {}",
        p_user.branch, p_oidc.branch
    );

    // 2. Replacement race after verification on `sparql_update`: create bobq's queue branch,
    //    then replace it with a non-queue branch of the same name right before publish.
    let seed = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "qiso",
            "update": "INSERT DATA { <urn:bobq> <urn:p> \"seed\" }",
            "dryRun": false,
        }),
        &[("authorization", &b("bobq"))],
    )
    .await;
    assert_eq!(seed["isError"], false, "{seed}");
    let q_info = ds.store.branch_info("proposals.bobq.updates").unwrap();
    let q_ds = s
        .state
        .branch_dataset(&ds, "proposals.bobq.updates")
        .unwrap();
    let ds_hook = ds.clone();
    q_ds.store.set_failpoint(
        "before-publish-gate",
        Some(Arc::new(move |_| {
            let ds_rep = ds_hook.clone();
            std::thread::spawn(move || {
                ds_rep
                    .dataset
                    .delete_branch_with_id(
                        "proposals.bobq.updates",
                        q_info.id,
                        &sparkles::branch::DeleteOptions {
                            force: true,
                            reparent: false,
                            release_holds: false,
                        },
                    )
                    .unwrap();
                ds_rep
                    .store
                    .create_branch("proposals.bobq.updates", &Default::default())
                    .unwrap();
            })
            .join()
            .expect("replacement thread should finish");
        })),
    );
    let replaced_res = tool(
        &s.app,
        "sparql_update",
        json!({
            "dataset": "qiso",
            "update": "INSERT DATA { <urn:bobq> <urn:p> \"after-replace\" }",
            "dryRun": false,
        }),
        &[("authorization", &b("bobq"))],
    )
    .await;
    q_ds.store.set_failpoint("before-publish-gate", None);
    assert_eq!(
        replaced_res["isError"], true,
        "same-name queue replacement must refuse write: {replaced_res}"
    );
    let replacement = ds.store.branch_info("proposals.bobq.updates").unwrap();
    assert_ne!(replacement.id, q_info.id);
    assert_eq!(
        replacement.ahead, 0,
        "replacement branch must remain untouched"
    );

    // 3. Replacement race on `assert_facts` (`conversationFacts: "review"`):
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { <urn:bobq> <http://www.w3.org/2000/01/rdf-schema#comment> \"init\" }",
        &Default::default(),
    )
    .unwrap();
    let af_seed = tool(
        &s.app,
        "assert_facts",
        json!({
            "dataset": "qiso",
            "graph": "https://example.org/sessions/bobq",
            "allowUnknownIris": true,
            "facts": [{
                "s": "<urn:bobq>",
                "p": "<http://www.w3.org/2000/01/rdf-schema#comment>",
                "o": "\"seed-fact\""
            }],
        }),
        &[("authorization", &b("bobq"))],
    )
    .await;
    assert_eq!(af_seed["isError"], false, "{af_seed}");
    let inbox_info = ds.store.branch_info("proposals.bobq.inbox").unwrap();
    let inbox_ds = s.state.branch_dataset(&ds, "proposals.bobq.inbox").unwrap();
    let ds_hook2 = ds.clone();
    inbox_ds.store.set_failpoint(
        "before-publish-gate",
        Some(Arc::new(move |_| {
            let ds_rep = ds_hook2.clone();
            std::thread::spawn(move || {
                ds_rep
                    .dataset
                    .delete_branch_with_id(
                        "proposals.bobq.inbox",
                        inbox_info.id,
                        &sparkles::branch::DeleteOptions {
                            force: true,
                            reparent: false,
                            release_holds: false,
                        },
                    )
                    .unwrap();
                ds_rep
                    .store
                    .create_branch("proposals.bobq.inbox", &Default::default())
                    .unwrap();
            })
            .join()
            .expect("inbox replacement thread should finish");
        })),
    );
    let af_replaced = tool(
        &s.app,
        "assert_facts",
        json!({
            "dataset": "qiso",
            "graph": "https://example.org/sessions/bobq",
            "allowUnknownIris": true,
            "facts": [{
                "s": "<urn:bobq>",
                "p": "<http://www.w3.org/2000/01/rdf-schema#comment>",
                "o": "\"replaced-fact\""
            }],
        }),
        &[("authorization", &b("bobq"))],
    )
    .await;
    inbox_ds.store.set_failpoint("before-publish-gate", None);
    assert_eq!(
        af_replaced["isError"], true,
        "same-name inbox replacement must refuse assert_facts: {af_replaced}"
    );
    let inbox_rep = ds.store.branch_info("proposals.bobq.inbox").unwrap();
    assert_ne!(inbox_rep.id, inbox_info.id);
    assert_eq!(inbox_rep.ahead, 0, "replacement inbox must stay untouched");
}

/// r2 P2.2: Stored-query eligibility rejects GROUP_CONCAT, unordered LIMIT/OFFSET slices,
/// and REDUCED; transient evaluation failure preserves last good watcher state so an
/// unchanged retry emits zero spurious notifications; unordered queries with >100 rows
/// stay stable across actual re-evaluation without page-cut drift.
#[tokio::test]
async fn demo21_r3_p2_2_stored_query_eligibility_failure_preservation_and_unordered_stability() {
    let s = demo_server(vec!["--mcp-allow-update", "--mcp-profile", "all"]);
    let ds = s.state.get(DS).unwrap();

    // Seed >100 public rows (120 rows, exceeding default MCP maxRows=100).
    let mut inserts =
        String::from("INSERT DATA { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ");
    for i in 0..120 {
        inserts.push_str(&format!("<urn:item:{i}> <urn:p> \"v{i}\" . "));
    }
    inserts.push_str("} }");
    sparkles::sparql::update::update(&ds.store, &inserts, &Default::default()).unwrap();

    for (name, query) in [
        (
            "bad_group_concat",
            "SELECT (GROUP_CONCAT(?o; separator=\",\") AS ?g) WHERE { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ?s <urn:p> ?o } }",
        ),
        (
            "bad_unordered_slice",
            "SELECT ?s WHERE { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ?s <urn:p> ?o } } LIMIT 5",
        ),
        (
            "bad_reduced",
            "SELECT REDUCED ?s WHERE { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ?s <urn:p> ?o } }",
        ),
        (
            "bad_tied_order_slice",
            "SELECT ?s WHERE { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ?s <urn:p> ?rank } } ORDER BY ?rank LIMIT 1",
        ),
        (
            "bad_ordered_slice",
            "SELECT ?s WHERE { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ?s <urn:p> ?o } } ORDER BY ?s LIMIT 5",
        ),
        (
            "ok_ordered_full",
            "SELECT ?s WHERE { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ?s <urn:p> ?o } } ORDER BY ?s",
        ),
        (
            "ok_unordered_large",
            "SELECT ?s ?o WHERE { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ?s <urn:p> ?o } }",
        ),
    ] {
        let put = http_json(
            &s,
            "PUT",
            &format!("/api/v1/datasets/{DS}/stored-queries/{name}"),
            "reviewer-claire",
            Some(&json!({"query": query, "mcp": true})),
        )
        .await;
        assert!(put.status.is_success(), "{name}: {}", put.text());
    }

    // Ineligible queries (including tied/ordered slices) are refused by resources/read,
    // while un-sliced ordered + unordered full queries pass (r3 P2.2).
    for bad in [
        "bad_group_concat",
        "bad_unordered_slice",
        "bad_tied_order_slice",
        "bad_ordered_slice",
        "bad_reduced",
    ] {
        let r = modern(
            &s.app,
            "resources/read",
            json!({"uri": format!("sparkles://{DS}/queries/{bad}/results")}),
            &[("authorization", &b("public-agent"))],
        )
        .await;
        assert!(
            r.rpc().get("error").is_some(),
            "order-sensitive query {bad} must be ineligible as a results resource: {}",
            r.rpc()
        );
    }
    let ok_ordered = modern(
        &s.app,
        "resources/read",
        json!({"uri": format!("sparkles://{DS}/queries/ok_ordered_full/results")}),
        &[("authorization", &b("public-agent"))],
    )
    .await;
    assert!(
        ok_ordered.rpc().get("error").is_none(),
        "{}",
        ok_ordered.rpc()
    );

    // Watch `ok_unordered_large` (120 rows > default maxRows 100) as restricted `public-agent`.
    let mcp = McpServer::new(
        s.state.clone(),
        McpConfig {
            watch_interval: Duration::from_millis(25),
            ..McpConfig::default()
        },
    );
    let pub_grants = s
        .state
        .auth
        .as_ref()
        .unwrap()
        .policy()
        .identity_grants(&Identity {
            kind: AuthKind::User,
            name: "public-agent".into(),
            display_name: None,
            groups: Vec::new(),
        })
        .unwrap();
    let pub_principal = Principal::new(
        AuthKind::User,
        "public-agent",
        Scheme::Basic,
        Access::of(pub_grants),
    );
    let uri = format!("sparkles://{DS}/queries/ok_unordered_large/results");
    let mut watcher = mcp.watcher(
        pub_principal,
        &Watch {
            tools: false,
            resources: false,
            uris: vec![uri.clone()],
        },
    );

    // 1. Force a transient evaluation failure scoped to THIS dataset + query (r3 P2.7).
    let _fail_guard_1 = crate::mcp::notify::install_fail_next_watch_query(
        ds.store.owner_dataset_id(),
        "ok_unordered_large",
    );
    // Re-put the exact same query (same content, version bumps -> forces evaluation path).
    let reput = http_json(
        &s,
        "PUT",
        &format!("/api/v1/datasets/{DS}/stored-queries/ok_unordered_large"),
        "reviewer-claire",
        Some(&json!({
            "query": "SELECT ?s ?o WHERE { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ?s <urn:p> ?o } }",
            "mcp": true,
            "description": "force re-eval"
        })),
    )
    .await;
    assert!(reput.status.is_success(), "{}", reput.text());
    let _ = tokio::time::timeout(Duration::from_millis(150), watcher.next()).await;
    drop(_fail_guard_1);

    // Now test strictly unchanged query version: inject a hidden-only commit -> must emit
    // ZERO notifications!
    sparkles::sparql::update::update(
        &ds.store,
        &format!("INSERT DATA {{ GRAPH <{G_ACCEPTED_RES}> {{ <urn:sec:x> <urn:p> \"h\" }} }}"),
        &Default::default(),
    )
    .unwrap();
    let hidden_evt = tokio::time::timeout(Duration::from_millis(120), watcher.next()).await;
    assert!(
        hidden_evt.is_err(),
        "hidden-only commit must not notify unordered >100-row stored query: {hidden_evt:?}"
    );

    // Trigger a genuine re-evaluation with a scoped transient failure on the first poll,
    // then verify the retry computes the EXACT same 120-row multiset hash and emits ZERO
    // spurious notifications!
    let _fail_guard_2 = crate::mcp::notify::install_fail_next_watch_query(
        ds.store.owner_dataset_id(),
        "ok_unordered_large",
    );
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { <urn:tmp:a> <urn:other> \"1\" } }",
        &Default::default(),
    )
    .unwrap();
    let spurious = tokio::time::timeout(Duration::from_millis(200), watcher.next()).await;
    assert!(
        spurious.is_err(),
        "transient evaluation failure followed by unchanged 120-row multiset retry must not emit spurious update: {spurious:?}"
    );
    drop(_fail_guard_2);
}

/// r2 P2.3: An admitted `subscriptions/listen` HTTP request blocked on a held dataset
/// writer must exit promptly on cancellation/drop and release its MCP tool concurrency
/// slot so subsequent tool calls proceed while the writer is still held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo21_r3_p2_3_subscription_route_cancellation_recovers_slot() {
    let s = open(&["--mcp-max-concurrent", "1"], false);
    let ds = s.state.get("t").unwrap();

    // Hold the dataset writer lock so any unbounded `head_commit()` would stall forever.
    let _writer = ds.store.write();

    let body = json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "subscriptions/listen",
        "params": {
            "_meta": m(),
            "notifications": {
                "resourceSubscriptions": [
                    "sparkles://t/graphs/default",
                    "sparkles://t/branches"
                ]
            }
        }
    });
    let mut req = Request::builder()
        .method("POST")
        .uri("/mcp")
        .extension(ConnectInfo(Peer::Tcp("127.0.0.2:1".parse().unwrap())));
    for (k, v) in [
        ACCEPT,
        JSON_CT,
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "subscriptions/listen"),
    ] {
        req = req.header(k, v);
    }
    let resp = s
        .app
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);

    // Wait for the subscription handler to acquire the sole `--mcp-max-concurrent 1` slot
    // while blocked waiting on `_writer`, confirmed when a snapshot-only `sparql_query`
    // times out waiting for the slot.
    let acquire_deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        let probe = tokio::time::timeout(
            Duration::from_millis(80),
            tool(
                &s.app,
                "sparql_query",
                json!({"dataset": "t", "query": "ASK { ?s ?p ?o }"}),
                &[],
            ),
        )
        .await;
        if probe.is_err() {
            break;
        }
        assert!(
            std::time::Instant::now() < acquire_deadline,
            "subscription route did not acquire the sole MCP concurrency slot while writer held"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    // Cancel the HTTP subscription response stream while `_writer` is STILL held.
    drop(resp);

    // The blocking worker must honor cancel promptly and release the sole slot permit so
    // a snapshot-only `sparql_query` succeeds while `_writer` is still held.
    let recovered = tokio::time::timeout(
        Duration::from_secs(2),
        tool(
            &s.app,
            "sparql_query",
            json!({"dataset": "t", "query": "ASK { ?s ?p ?o }"}),
            &[],
        ),
    )
    .await
    .expect("MCP concurrency slot permit was not recovered after subscription cancellation while writer held");
    assert_eq!(recovered["isError"], false, "{recovered}");
}

/// r2 P2.4: Graph and entity cursor fingerprints are pinned to the captured commit rather
/// than the latest snapshot, so an interleaved writer followed by history loss cannot
/// poison the cursor baseline and suppress a visible change.
#[tokio::test]
async fn demo21_r3_p2_4_pinned_fingerprint_survives_interleaved_writer_and_history_loss() {
    let dir = tempfile::tempdir().unwrap();
    let opts = StoreOptions {
        history_max_generations: 1,
        change_log: false,
        ..Default::default()
    };
    let st = AppState::new(dir.path(), opts, Duration::from_secs(30)).unwrap();
    crate::mcp::http::set_conf(&st, Some(conf(&st, &["--mcp-allow-update"]))).unwrap();
    let state = Arc::new(st);
    let ds = state.attach("pin", DbType::Persistent, None).unwrap();
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { <urn:e:1> <urn:p> \"initial\" }",
        &Default::default(),
    )
    .unwrap();

    let mcp = McpServer::new(
        state.clone(),
        McpConfig {
            watch_interval: Duration::from_millis(25),
            ..McpConfig::default()
        },
    );
    let uri = "sparkles://pin/graphs/default".to_string();

    // Inject an interleaved visible commit AFTER `head` is captured during initial cursor
    // setup and BEFORE the cursor computes its baseline fingerprint.
    let ds_interleave = ds.clone();
    let injected = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let injected_hook = injected.clone();
    let _head_hook_guard = crate::mcp::notify::install_after_watch_head_capture(
        ds.store.owner_dataset_id(),
        uri.clone(),
        move |_, captured| {
            if !injected_hook.swap(true, std::sync::atomic::Ordering::AcqRel) {
                assert_eq!(captured, 1);
                sparkles::sparql::update::update(
                    &ds_interleave.store,
                    "INSERT DATA { <urn:e:2> <urn:p> \"interleaved-visible\" }",
                    &Default::default(),
                )
                .unwrap();
            }
        },
    );

    let mut watcher = mcp.watcher(
        Principal::local(),
        &Watch {
            tools: false,
            resources: false,
            uris: vec![uri.clone()],
        },
    );
    drop(_head_hook_guard);
    assert!(
        injected.load(std::sync::atomic::Ordering::Acquire),
        "interleaved commit hook should have fired"
    );

    // Compact and prune history so commit 1 (the cursor's commit) is no longer retained,
    // forcing the history-loss fingerprint fallback on the next poll!
    ds.store.compact().unwrap();
    ds.store.history_tick().unwrap();
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { GRAPH <urn:g:other> { <urn:x> <urn:p> \"advance-1\" } }",
        &Default::default(),
    )
    .unwrap();
    ds.store.compact().unwrap();
    ds.store.history_tick().unwrap();
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { GRAPH <urn:g:other> { <urn:x> <urn:p> \"advance-2\" } }",
        &Default::default(),
    )
    .unwrap();
    ds.store.compact().unwrap();
    ds.store.history_tick().unwrap();

    // Verify commit 1 really is unretained (`HistoryGone`) so this test genuinely exercises
    // the history-loss fallback path.
    let diff_err = ds
        .store
        .diff(
            &sparkles::history::At::Commit(1),
            &sparkles::history::At::Commit(ds.store.head_commit().seq),
            &Default::default(),
        )
        .err();
    assert!(
        matches!(diff_err, Some(sparkles::Error::HistoryGone(_))),
        "expected HistoryGone after compaction + history_tick, got {diff_err:?}"
    );

    // Even across forced history loss, the pinned commit-1 fingerprint differs from the
    // latest default graph (which holds the interleaved visible triple), so the watcher
    // MUST emit `Change::Updated(uri)`!
    let ev = tokio::time::timeout(Duration::from_secs(2), watcher.next())
        .await
        .expect("pinned fingerprint must detect interleaved visible change across history loss");
    assert_eq!(ev, Change::Updated(uri));
}

/// r2 P2.5: Adding hidden inferred quads to a handed-off source branch must not change
/// the restricted recipient's merge preview output (no `merge.inferences.excluded` leak).
#[tokio::test]
async fn demo21_r3_p2_5_restricted_merge_preview_hides_inferred_count() {
    let hash = |u: &str| hash_password_with(&format!("{u}-pw"), 8, 1, 1).unwrap();
    let s = build(Fixture {
        mcp: Some(vec!["--mcp-allow-update", "--mcp-profile", "all"]),
        extra: format!(
            r#"
[[users]]
name = "creator"
password = "{creator}"
datasets = {{ "infp" = "admin" }}

[[users]]
name = "recipient"
password = "{recip}"
[[users.grants]]
dataset = "infp"
level = "write"
graphs = ["urn:g:pub"]
branches = ["main", "scratch-inf"]
"#,
            creator = hash("creator"),
            recip = hash("recipient"),
        ),
        ..Default::default()
    });
    let ds = s.state.attach("infp", DbType::Persistent, None).unwrap();

    let created = tool(
        &s.app,
        "create_branch",
        json!({"dataset": "infp", "name": "scratch-inf"}),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(created["isError"], false, "{created}");
    let handed = tool(
        &s.app,
        "handoff_branch",
        json!({"dataset": "infp", "name": "scratch-inf", "to": ["user:recipient"]}),
        &[("authorization", &b("creator"))],
    )
    .await;
    assert_eq!(handed["isError"], false, "{handed}");

    let bds = s.state.branch_dataset(&ds, "scratch-inf").unwrap();
    sparkles::sparql::update::update(
        &bds.store,
        "INSERT DATA { GRAPH <urn:g:pub> { <urn:s> <urn:p> \"vis\" } }",
        &Default::default(),
    )
    .unwrap();

    let mut before = tool(
        &s.app,
        "merge_branch",
        json!({"dataset": "infp", "source": "scratch-inf", "dryRun": true}),
        &[("authorization", &b("recipient"))],
    )
    .await["structuredContent"]
        .clone();
    assert!(
        before["merge"].get("inferences").is_none(),
        "restricted preview must omit merge.inferences: {before}"
    );

    // Now add quads to `urn:x-sparkles:inferred` on the source branch (hidden from recipient).
    sparkles::sparql::update::update(
        &bds.store,
        &format!(
            "INSERT DATA {{ GRAPH <{}> {{ <urn:inf:1> <urn:p> \"hidden-inf\" . <urn:inf:2> <urn:p> \"hidden-inf-2\" }} }}",
            sparkles::store::INFERRED_GRAPH
        ),
        &Default::default(),
    )
    .unwrap();

    let mut after = tool(
        &s.app,
        "merge_branch",
        json!({"dataset": "infp", "source": "scratch-inf", "dryRun": true}),
        &[("authorization", &b("recipient"))],
    )
    .await["structuredContent"]
        .clone();
    assert!(
        after["merge"].get("inferences").is_none(),
        "restricted preview must still omit merge.inferences after hidden inferred writes: {after}"
    );

    // Strip only non-inferred head/timing/commit-seq message fields and confirm previews match.
    for v in [&mut before, &mut after] {
        v.as_object_mut().unwrap().remove("elapsedMs");
        v.as_object_mut().unwrap().remove("expect");
        v.as_object_mut().unwrap().remove("message");
        if let Some(m) = v["merge"].as_object_mut() {
            m.remove("source");
        }
    }
    assert_eq!(
        before, after,
        "hidden inferred toggles must not change restricted merge preview"
    );

    // Also compare two single-commit sibling branches (one with hidden inferred quads in
    // commit 1, one without) and confirm admin sees `merge.inferences` while restricted omits it.
    ds.store
        .create_branch("scratch-inf-same", &Default::default())
        .unwrap();
    ds.store
        .set_branch_scratch(
            "scratch-inf-same",
            Some(sparkles::branch::Scratch {
                creator: "user:creator".into(),
                keep: false,
                shared_with: vec!["user:recipient".into()],
                review_queue: None,
            }),
        )
        .unwrap();
    let bds_same = s.state.branch_dataset(&ds, "scratch-inf-same").unwrap();
    sparkles::sparql::update::update(
        &bds_same.store,
        &format!(
            "INSERT DATA {{ GRAPH <urn:g:pub> {{ <urn:pub:1> <urn:p> \"visible\" }} GRAPH <{}> {{ <urn:inf:1> <urn:p> \"hidden-inf\" }} }}",
            sparkles::store::INFERRED_GRAPH
        ),
        &Default::default(),
    )
    .unwrap();
    let admin_preview = tool(
        &s.app,
        "merge_branch",
        json!({"dataset": "infp", "source": "scratch-inf-same", "dryRun": true}),
        &[("authorization", &b("creator"))],
    )
    .await["structuredContent"]
        .clone();
    assert_eq!(
        admin_preview["merge"]["inferences"]["excluded"], 1,
        "unrestricted caller should still see excluded inferred count: {admin_preview}"
    );
    let restricted_same = tool(
        &s.app,
        "merge_branch",
        json!({"dataset": "infp", "source": "scratch-inf-same", "dryRun": true}),
        &[("authorization", &b("recipient"))],
    )
    .await["structuredContent"]
        .clone();
    assert!(
        restricted_same["merge"].get("inferences").is_none(),
        "restricted caller must omit merge.inferences on single-commit inferred branch: {restricted_same}"
    );
}

/// r2 P3.1: Restricted stored-query resources render as JSON with no `commit`, `atCommit`,
/// or `elapsedMs` and stay byte-identical across hidden-only commits; out-of-band
/// `ResourceRenderOpts` forces JSON even when a stored definition declares an optional
/// `format` parameter, and suppresses commit/atCommit in table output too.
#[tokio::test]
async fn demo21_r3_p3_1_format_param_and_byte_exact_restricted_query_resource() {
    let s = demo_server(vec!["--mcp-allow-update", "--mcp-profile", "all"]);
    let ds = s.state.get(DS).unwrap();
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { <urn:f1> <urn:p> \"v1\" } }",
        &Default::default(),
    )
    .unwrap();

    let put = http_json(
        &s,
        "PUT",
        &format!("/api/v1/datasets/{DS}/stored-queries/restricted_res"),
        "reviewer-claire",
        Some(&json!({
            "query": "SELECT ?s ?tag WHERE { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ?s <urn:p> \"v1\" } }",
            "mcp": true,
            "parameters": {
                "tag": { "type": "string", "default": "table" }
            }
        })),
    )
    .await;
    assert!(put.status.is_success(), "{}", put.text());

    let uri = format!("sparkles://{DS}/queries/restricted_res/results");
    let read_raw = || {
        let app = s.app.clone();
        let uri = uri.clone();
        async move {
            let r = modern(
                &app,
                "resources/read",
                json!({"uri": uri}),
                &[("authorization", &b("public-agent"))],
            )
            .await;
            assert!(r.rpc().get("error").is_none(), "{}", r.rpc());
            r.rpc()["result"]["contents"][0]["text"]
                .as_str()
                .unwrap()
                .to_string()
        }
    };

    let raw_before = read_raw().await;
    let parsed: J = serde_json::from_str(&raw_before)
        .unwrap_or_else(|e| panic!("expected JSON for stored-query resource ({e}): {raw_before}"));
    assert!(parsed.get("commit").is_none(), "{parsed}");
    assert!(parsed.get("elapsedMs").is_none(), "{parsed}");

    // Hidden-only commit advances dataset head.
    sparkles::sparql::update::update(
        &ds.store,
        &format!("INSERT DATA {{ GRAPH <{G_ACCEPTED_RES}> {{ <urn:h> <urn:p> \"sec\" }} }}"),
        &Default::default(),
    )
    .unwrap();

    let raw_after = read_raw().await;
    assert_eq!(
        raw_before, raw_after,
        "restricted stored-query resource must be strictly byte-identical across hidden-only commits"
    );

    // Also verify out-of-band `ResourceRenderOpts` on a StoredTool carrying an optional
    // parameter literally named `format` (defaulting to "table"): forcing JSON must ignore
    // the parameter name collision, and table output with `omit_commit` must omit `commit`
    // and `atCommit`.
    let mcp = McpServer::new(s.state.clone(), McpConfig::default());
    let public_grants = s
        .state
        .auth
        .as_ref()
        .unwrap()
        .policy()
        .identity_grants(&Identity {
            kind: AuthKind::User,
            name: "public-agent".into(),
            display_name: None,
            groups: Vec::new(),
        })
        .unwrap();
    let make_call = || crate::mcp::Call {
        arrived: std::time::Instant::now(),
        cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
        request_id: "p3-1-format-opt".into(),
        principal: Principal::new(
            AuthKind::User,
            "public-agent",
            Scheme::Bearer,
            Access::of(public_grants.clone()),
        ),
        headers: None,
        held: None,
        grant: None,
        preparation: None,
        stored_writes: None,
    };
    let stored: sparkles::stored::Stored = serde_json::from_value(json!({
        "version": 1,
        "created": "2026-01-01T00:00:00Z",
        "digest": "test",
        "definition": {
            "query": "SELECT ?s ?format WHERE { GRAPH <urn:x-sparkles:demo:agent-memory:graph:entities> { ?s <urn:p> \"v1\" } }",
            "mcp": true,
            "parameters": {
                "format": { "type": "string", "default": "table" }
            }
        }
    }))
    .unwrap();
    let stored_with_format = crate::mcp::stored::StoredTool {
        name: format!("{DS}__with_format_param"),
        dataset: ds.clone(),
        query: "with_format_param".into(),
        stored,
        kind: sparkles::stored::Kind::Select,
    };
    let outcome_text = |out: crate::mcp::Outcome| match out {
        crate::mcp::Outcome::Text(t) => t,
        crate::mcp::Outcome::Retained(p) => p.as_str().to_string(),
        crate::mcp::Outcome::Structured(v) => v.to_string(),
    };
    let json_text = outcome_text(
        mcp.run_stored_query_def(
            stored_with_format.clone(),
            serde_json::Map::new(),
            make_call(),
            crate::mcp::tools::ResourceRenderOpts {
                force_format: Some(crate::mcp::tools::Format::Json),
                omit_commit: true,
                omit_elapsed_ms: true,
                omit_reasoning: true,
            },
        )
        .await
        .expect("out-of-band JSON render must succeed even with `format` param"),
    );
    let json_val: J = serde_json::from_str(&json_text)
        .unwrap_or_else(|e| panic!("expected JSON ({e}): {json_text}"));
    assert!(json_val.get("commit").is_none(), "{json_val}");
    assert!(json_val.get("elapsedMs").is_none(), "{json_val}");

    let table_text = outcome_text(
        mcp.run_stored_query_def(
            stored_with_format,
            serde_json::Map::new(),
            make_call(),
            crate::mcp::tools::ResourceRenderOpts {
                force_format: Some(crate::mcp::tools::Format::Table),
                omit_commit: true,
                omit_elapsed_ms: true,
                omit_reasoning: true,
            },
        )
        .await
        .expect("out-of-band table render must succeed"),
    );
    assert!(
        !table_text.contains("commit ") && !table_text.contains("atCommit"),
        "table output with omit_commit must not leak commit or atCommit: {table_text}"
    );
}

/// r2 P3.2 & r3 P3.2: Runtime principal-ID validation and OpenAPI/MCP schemas agree
/// across every Unicode scalar value (including U+FEFF, C0/C1 controls, and all Unicode
/// `White_Space` characters), and document normalization and the 200-byte UTF-8 bound.
#[test]
fn demo21_r3_p3_2_recipient_schema_matches_runtime_validator() {
    fn ecma_to_rust_regex(ecma: &str) -> regex::Regex {
        let mut out = String::with_capacity(ecma.len() + 32);
        let bytes = ecma.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'\\' && i + 5 < bytes.len() && bytes[i + 1] == b'u' {
                out.push_str("\\u{");
                out.push_str(&ecma[i + 2..i + 6]);
                out.push('}');
                i += 6;
            } else {
                out.push(bytes[i] as char);
                i += 1;
            }
        }
        regex::Regex::new(&out).expect("translated schema pattern must compile")
    }

    let spec = sparkles_runtime::openapi::build("test");
    let openapi_pats = [
        &spec["components"]["schemas"]["BranchPatch"]["properties"]["sharedWith"],
        &spec["components"]["schemas"]["Branch"]["properties"]["scratch"]["properties"]["sharedWith"],
    ];
    let mut compiled = Vec::new();
    for path in openapi_pats {
        let pat = path["items"]["pattern"].as_str().unwrap();
        assert_eq!(pat, sparkles::branch::PRINCIPAL_ID_PATTERN);
        assert!(
            !pat.contains("\\s"),
            "ECMA \\s includes U+FEFF and diverges from Rust trim(): {pat}"
        );
        compiled.push(ecma_to_rust_regex(pat));
        let desc = path["description"].as_str().unwrap();
        assert!(
            desc.contains("200") && desc.contains("UTF-8") && desc.contains("trim"),
            "OpenAPI sharedWith description must document trimming and 200-byte UTF-8 limit: {desc}"
        );
    }
    // Also exercise the MCP `handoff_branch` schema pattern directly.
    let handoff_tool = crate::mcp::branches::tool_defs(&McpConfig::default())
        .into_iter()
        .find(|t| t.name == "handoff_branch")
        .expect("handoff_branch tool must exist");
    let mcp_pat = handoff_tool.input["properties"]["to"]["items"]["pattern"]
        .as_str()
        .unwrap();
    assert_eq!(mcp_pat, sparkles::branch::PRINCIPAL_ID_PATTERN);
    compiled.push(ecma_to_rust_regex(mcp_pat));

    for bad in [
        "user:   ",
        "user: alice",
        "user:alice ",
        "token:\tfoo",
        "oidc:\u{0085}sub",
        "proxy:\u{009f}name",
        "user:\u{0000}nul",
        "user:\u{007f}del",
        "user:\u{00a0}nbsp",
        "user:\u{3000}ideographic",
    ] {
        assert!(
            !sparkles::branch::is_valid_principal_id(bad),
            "runtime must reject {bad:?}"
        );
        for re in &compiled {
            assert!(!re.is_match(bad), "schema regex must reject {bad:?}");
        }
    }
    for good in [
        "user:a",
        "proxy:Jane Doe",
        "local",
        "anonymous",
        "user:\u{feff}alice",
        "user:alice\u{feff}",
    ] {
        assert!(
            sparkles::branch::is_valid_principal_id(good),
            "runtime must accept {good:?}"
        );
        for re in &compiled {
            assert!(re.is_match(good), "schema regex must accept {good:?}");
        }
    }

    // Exhaustively verify boundary and interior acceptance against `is_valid_principal_id`
    // across all 1,114,112 Unicode scalar values!
    let re = &compiled[0];
    for code in 0u32..=0x10FFFF {
        let Some(c) = char::from_u32(code) else {
            continue;
        };
        let single = format!("user:{c}");
        assert_eq!(
            re.is_match(&single),
            sparkles::branch::is_valid_principal_id(&single),
            "single-char mismatch at U+{code:04X}"
        );
        let leading = format!("user:{c}a");
        assert_eq!(
            re.is_match(&leading),
            sparkles::branch::is_valid_principal_id(&leading),
            "leading-char mismatch at U+{code:04X}"
        );
        let interior = format!("user:a{c}b");
        assert_eq!(
            re.is_match(&interior),
            sparkles::branch::is_valid_principal_id(&interior),
            "interior-char mismatch at U+{code:04X}"
        );
    }
}

/// r3 P2.1: Stored-results watches execute with dataset query defaults and configured
/// reasoning (including materialized default-graph inference overlays), matching
/// `resources/read` when an entailment appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo21_r4_p2_1_stored_ask_watch_uses_materialized_inference_overlay() {
    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    crate::mcp::http::set_conf(&st, Some(conf(&st, &["--mcp-allow-update"]))).unwrap();
    let state = Arc::new(st);
    let ds = state.attach("infwatch", DbType::Persistent, None).unwrap();
    let app = crate::http::router(state.clone());
    // Seed only the RDFS subclass axiom (no instance yet), and enable materialized RDFS
    // reasoning so the default graph overlays materialized inferences.
    sparkles::sparql::update::update(
        &ds.store,
        "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         INSERT DATA { <urn:Sub> rdfs:subClassOf <urn:Super> . }",
        &Default::default(),
    )
    .unwrap();
    let reason1 = send(
        &app,
        axum::http::Request::post("/api/v1/datasets/infwatch/reasoning")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(r#"{"profile":"rdfs"}"#))
            .unwrap(),
    )
    .await;
    assert!(reason1.status.is_success(), "{}", reason1.text());
    let wait_reason = |st: Arc<AppState>, id: String| async move {
        for _ in 0..400 {
            if let Some(t) = st.tasks.lock().iter().find(|t| t.id == id).cloned()
                && t.state != "running"
                && t.state != "queued"
            {
                return t;
            }
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
        panic!("reasoning task {id} did not finish");
    };
    let t1 = wait_reason(
        state.clone(),
        reason1.json()["id"].as_str().unwrap().to_string(),
    )
    .await;
    assert_eq!(t1.state, "done", "{t1:?}");

    // Register a stored ASK over the default graph checking the entailed type `<urn:Super>`.
    let put = send(
        &app,
        axum::http::Request::put("/api/v1/datasets/infwatch/stored-queries/has_super")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({
                    "query": "ASK { <urn:x> a <urn:Super> }",
                    "mcp": true
                }))
                .unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert!(put.status.is_success(), "{}", put.text());

    let uri = "sparkles://infwatch/queries/has_super/results".to_string();
    let before = modern(&app, "resources/read", json!({"uri": uri}), &[]).await;
    let before_json: J = serde_json::from_str(
        before.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(before_json["boolean"], false, "{before_json}");

    let mcp = McpServer::new(
        state.clone(),
        McpConfig {
            watch_interval: Duration::from_millis(25),
            ..McpConfig::default()
        },
    );
    let mut watcher = mcp.watcher(
        Principal::local(),
        &Watch {
            tools: false,
            resources: false,
            uris: vec![uri.clone()],
        },
    );

    // Assert `<urn:x> a <urn:Sub>` (still not directly `<urn:Super>`), then materialize
    // RDFS inferences so `<urn:x> a <urn:Super>` appears ONLY in the materialized overlay.
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { <urn:x> a <urn:Sub> . }",
        &Default::default(),
    )
    .unwrap();
    let reason2 = send(
        &app,
        axum::http::Request::post("/api/v1/datasets/infwatch/reasoning")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(r#"{"profile":"rdfs"}"#))
            .unwrap(),
    )
    .await;
    assert!(reason2.status.is_success(), "{}", reason2.text());
    let t2 = wait_reason(
        state.clone(),
        reason2.json()["id"].as_str().unwrap().to_string(),
    )
    .await;
    assert_eq!(t2.state, "done", "{t2:?}");

    let evt = tokio::time::timeout(Duration::from_secs(3), watcher.next())
        .await
        .expect("watcher must emit notification when entailed ASK result becomes true");
    assert_eq!(
        evt,
        Change::Updated(uri.clone()),
        "expected stored-query resource notification: {evt:?}"
    );
    let after = modern(&app, "resources/read", json!({"uri": uri}), &[]).await;
    let after_json: J = serde_json::from_str(
        after.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(after_json["boolean"], true, "{after_json}");
}

/// r3 P2.6: A restricted graph watch with >= 2 visible quads under evidence visibility
/// must not emit a spurious notification after a hidden-only write + compaction triggers
/// cross-generation state comparison (`BudgetExceeded` on `max_quads: 1`).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo21_r4_p2_6_restricted_graph_watch_ignores_hidden_only_change_after_compaction() {
    let s = demo_server(vec!["--mcp-allow-update", "--mcp-profile", "all"]);
    configure_evidence_from_manifest(&s).await;
    let ds = s.state.get(DS).unwrap();

    // Seed two visible quads in `G_ENTITIES` so cross-generation `compare_states` hits
    // `max_quads: 1` while sorting the unchanged visible quads.
    sparkles::sparql::update::update(
        &ds.store,
        &format!(
            "INSERT DATA {{ GRAPH <{G_ENTITIES}> {{ <urn:e:vis1> <urn:p> \"1\" . <urn:e:vis2> <urn:p> \"2\" . }} }}"
        ),
        &Default::default(),
    )
    .unwrap();

    let mcp = McpServer::new(
        s.state.clone(),
        McpConfig {
            watch_interval: Duration::from_millis(25),
            ..McpConfig::default()
        },
    );
    let pub_grants = s
        .state
        .auth
        .as_ref()
        .unwrap()
        .policy()
        .identity_grants(&Identity {
            kind: AuthKind::User,
            name: "public-agent".into(),
            display_name: None,
            groups: Vec::new(),
        })
        .unwrap();
    let pub_principal = Principal::new(
        AuthKind::User,
        "public-agent",
        Scheme::Basic,
        Access::of(pub_grants),
    );
    let uri = format!("sparkles://{DS}/graphs/{}", pct_encode(G_ENTITIES));
    let mut watcher = mcp.watcher(
        pub_principal,
        &Watch {
            tools: false,
            resources: false,
            uris: vec![uri.clone()],
        },
    );

    // Write ONLY to an unmanaged hidden graph outside `public-agent`'s read grants, then
    // compact at the newer head so the watcher compares across generations with 2 unchanged
    // visible quads in `G_ENTITIES`.
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { GRAPH <urn:x-sparkles:demo:agent-memory:graph:hidden-private> { <urn:sec:only> <urn:p> \"hidden\" } }",
        &Default::default(),
    )
    .unwrap();
    ds.store.compact().unwrap();

    let evt = tokio::time::timeout(Duration::from_millis(200), watcher.next()).await;
    assert!(
        evt.is_err(),
        "hidden-only write + compaction must not emit a spurious graph watch notification: {evt:?}"
    );
}

/// r3 P3.1: Role-matched approval-queue branch names must always keep all 12 hex digits
/// of the principal hash within the 64-byte branch limit, never falling back to 8 digits.
#[test]
fn demo21_r4_p3_1_long_role_queue_names_keep_12_hex_digits() {
    let p_a = Principal::new(
        AuthKind::User,
        "agent-alpha",
        Scheme::Basic,
        Access::of(crate::auth::Grants::default()),
    );
    let p_b = Principal::new(
        AuthKind::Token,
        "agent-alpha",
        Scheme::Bearer,
        Access::of(crate::auth::Grants::default()),
    );

    for role_len in [10usize, 32, 33, 35, 39] {
        let role = "r".repeat(role_len);
        for suffix in ["updates", "inbox"] {
            let a = crate::mcp::memory::policy::queue_branch_name(&p_a, &role, true, suffix);
            let b = crate::mcp::memory::policy::queue_branch_name(&p_b, &role, true, suffix);
            assert!(
                a.len() <= 64 && sparkles::branch::valid_name(&a),
                "role_len={role_len} suffix={suffix}: invalid name {a:?} (len={})",
                a.len()
            );
            assert!(
                a.starts_with(&format!("proposals.{role}.")),
                "must match proposals.{{role}}.* grant: {a:?}"
            );
            assert_ne!(
                a, b,
                "distinct principals must not collide for role_len={role_len}"
            );
            // Verify the hash component carries all 12 lowercase hex digits.
            let rest = a.strip_prefix(&format!("proposals.{role}.")).unwrap();
            let mid = rest.split('.').next().unwrap();
            let hex_part = mid
                .rsplit_once('-')
                .map(|(_, h)| h)
                .unwrap_or_else(|| mid.strip_prefix('p').unwrap_or(mid));
            assert_eq!(
                hex_part.len(),
                12,
                "role_len={role_len} suffix={suffix}: expected 12 hex digits in {a:?}, got {hex_part:?}"
            );
            assert!(
                hex_part
                    .bytes()
                    .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
                "expected lowercase hex in {a:?}"
            );
        }
    }

    // Beyond 39 bytes, a 12-hex name under `proposals.{role}.*` cannot fit in 64 bytes:
    // it must refuse via `valid_name` rather than silently truncating to 8 hex digits.
    let too_long_role = "r".repeat(40);
    let too_long =
        crate::mcp::memory::policy::queue_branch_name(&p_a, &too_long_role, true, "updates");
    assert!(
        !sparkles::branch::valid_name(&too_long),
        "40-byte role must fail valid_name instead of truncating hash below 12 hex digits: {too_long:?}"
    );
}

/// r4 P2.3: Stored-query cursors must include the dataset's semantic query configuration
/// so switching reasoning mode via `PUT /api/v1/datasets/{ds}/settings/reason-query` or installing a
/// `ReasoningRecord` at the same RDF head invalidates the cursor and emits an update.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo21_r5_p2_3_stored_query_watch_detects_reasoning_change_at_same_head() {
    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    crate::mcp::http::set_conf(&st, Some(conf(&st, &["--mcp-allow-update"]))).unwrap();
    let state = Arc::new(st);
    let ds = state.attach("r5cfg", DbType::Persistent, None).unwrap();
    let app = crate::http::router(state.clone());

    sparkles::sparql::update::update(
        &ds.store,
        "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         INSERT DATA { <urn:Sub> rdfs:subClassOf <urn:Super> . <urn:x> a <urn:Sub> . }",
        &Default::default(),
    )
    .unwrap();

    // Enable query-time demand RDFS via `PUT /api/v1/datasets/{ds}/settings/reason-query` (no RDF commit).
    let put_demand = send(
        &app,
        axum::http::Request::put("/api/v1/datasets/r5cfg/settings/reason-query")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(
                r#"{"default":"demand","profile":"rdfs"}"#,
            ))
            .unwrap(),
    )
    .await;
    assert!(put_demand.status.is_success(), "{}", put_demand.text());

    // Register a stored ASK query over the default graph checking the entailed type.
    let put_q = send(
        &app,
        axum::http::Request::put("/api/v1/datasets/r5cfg/stored-queries/has_super")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({
                    "query": "ASK { <urn:x> a <urn:Super> }",
                    "mcp": true
                }))
                .unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert!(put_q.status.is_success(), "{}", put_q.text());

    let uri = "sparkles://r5cfg/queries/has_super/results".to_string();
    let r_demand = modern(&app, "resources/read", json!({"uri": uri}), &[]).await;
    let r_demand_json: J = serde_json::from_str(
        r_demand.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r_demand_json["boolean"], true, "{r_demand_json}");
    assert!(
        r_demand_json.get("reasoning").is_none(),
        "results resource JSON must omit cache-dependent reasoning telemetry: {r_demand_json}"
    );

    let mcp = McpServer::new(
        state.clone(),
        McpConfig {
            watch_interval: Duration::from_millis(25),
            ..McpConfig::default()
        },
    );
    let mut watcher = mcp.watcher(
        Principal::local(),
        &Watch {
            tools: false,
            resources: false,
            uris: vec![uri.clone()],
        },
    );

    // Part A: switch default reasoning mode from `demand` to `false` at the SAME RDF head.
    let head_before = ds.store.head_commit().seq;
    let put_off = send(
        &app,
        axum::http::Request::put("/api/v1/datasets/r5cfg/settings/reason-query")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(r#"{"default":"false"}"#))
            .unwrap(),
    )
    .await;
    assert!(put_off.status.is_success(), "{}", put_off.text());
    assert_eq!(
        ds.store.head_commit().seq,
        head_before,
        "PUT /$/reason/{{ds}}/query must not advance RDF head"
    );

    let evt = tokio::time::timeout(Duration::from_secs(3), watcher.next())
        .await
        .expect("watcher must detect reasoning mode change at the same RDF head");
    assert_eq!(evt, Change::Updated(uri.clone()));

    let r_off = modern(&app, "resources/read", json!({"uri": uri}), &[]).await;
    let r_off_json: J = serde_json::from_str(
        r_off.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r_off_json["boolean"], false, "{r_off_json}");

    // Part B: simulate the post-commit, pre-record poll window during initial materialization:
    // clear query-time setting (back to default materialized mode), write the inferred triple
    // into `urn:sparkles:inferred` while `ReasoningRecord` is still absent, start a watcher,
    // and then install the `ReasoningRecord` at the SAME RDF head.
    let del_q = send(
        &app,
        axum::http::Request::delete("/api/v1/datasets/r5cfg/settings/reason-query")
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert!(del_q.status.is_success(), "{}", del_q.text());
    sparkles::sparql::update::update(
        &ds.store,
        &format!(
            "INSERT DATA {{ GRAPH <{}> {{ <urn:x> a <urn:Super> . }} }}",
            sparkles::reasoning::INFERRED_GRAPH
        ),
        &Default::default(),
    )
    .unwrap();
    assert!(ds.read_reasoning().is_none());

    let head_mat = ds.store.head_commit().seq;
    let mut watcher2 = mcp.watcher(
        Principal::local(),
        &Watch {
            tools: false,
            resources: false,
            uris: vec![uri.clone()],
        },
    );
    let r_pre_rec = modern(&app, "resources/read", json!({"uri": uri}), &[]).await;
    let r_pre_rec_json: J = serde_json::from_str(
        r_pre_rec.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r_pre_rec_json["boolean"], false, "{r_pre_rec_json}");

    ds.set_reasoning(Some(sparkles::reasoning::ReasoningRecord {
        profile: "rdfs".into(),
        inferred: 1,
        commit: Some(head_mat),
        ..Default::default()
    }))
    .unwrap();
    assert_eq!(
        ds.store.head_commit().seq,
        head_mat,
        "installing ReasoningRecord must not advance RDF head"
    );

    let evt2 = tokio::time::timeout(Duration::from_secs(3), watcher2.next())
        .await
        .expect("watcher must detect ReasoningRecord installation at the same RDF head");
    assert_eq!(evt2, Change::Updated(uri.clone()));

    let r_post_rec = modern(&app, "resources/read", json!({"uri": uri}), &[]).await;
    let r_post_rec_json: J = serde_json::from_str(
        r_post_rec.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(r_post_rec_json["boolean"], true, "{r_post_rec_json}");
}

/// r4 P2.4: Demand cache hit/miss telemetry must not leak hidden-only writes into
/// stored-query resource JSON or watcher notifications.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo21_r5_p2_4_demand_cache_telemetry_does_not_leak_hidden_write() {
    let hash = |u: &str| hash_password_with(&format!("{u}-pw"), 8, 1, 1).unwrap();
    let s = build(Fixture {
        mcp: Some(vec!["--mcp-allow-update"]),
        extra: format!(
            r#"
[[users]]
name = "admin"
password = "{admin}"
datasets = {{ "r5leak" = "admin" }}

[[users]]
name = "defreader"
password = "{defreader}"
[[users.grants]]
dataset = "r5leak"
level = "read"
graphs = ["default"]
"#,
            admin = hash("admin"),
            defreader = hash("defreader"),
        ),
        ..Default::default()
    });
    let state = s.state.clone();
    let ds = state.attach("r5leak", DbType::Persistent, None).unwrap();
    let app = s.app.clone();
    let admin_hdr = b("admin");
    let reader_hdr = b("defreader");

    sparkles::sparql::update::update(
        &ds.store,
        "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
         INSERT DATA { <urn:Sub> rdfs:subClassOf <urn:Super> . <urn:x> a <urn:Sub> . }",
        &Default::default(),
    )
    .unwrap();

    // Materialize once so a `ReasoningRecord` is present (ensuring the watcher bypasses the
    // visible-diff shortcut), then switch query-time default to `demand` RDFS.
    let mat = send(
        &app,
        axum::http::Request::post("/api/v1/datasets/r5leak/reasoning")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header("authorization", &admin_hdr)
            .body(axum::body::Body::from(r#"{"profile":"rdfs"}"#))
            .unwrap(),
    )
    .await;
    assert!(mat.status.is_success(), "{}", mat.text());
    let task_id = mat.json()["id"].as_str().unwrap().to_string();
    for _ in 0..400 {
        if let Some(t) = state.tasks.lock().iter().find(|t| t.id == task_id).cloned()
            && t.state != "running"
            && t.state != "queued"
        {
            assert_eq!(t.state, "done", "{t:?}");
            break;
        }
        tokio::time::sleep(Duration::from_millis(15)).await;
    }

    let put_demand = send(
        &app,
        axum::http::Request::put("/api/v1/datasets/r5leak/settings/reason-query")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header("authorization", &admin_hdr)
            .body(axum::body::Body::from(
                r#"{"default":"demand","profile":"rdfs"}"#,
            ))
            .unwrap(),
    )
    .await;
    assert!(put_demand.status.is_success(), "{}", put_demand.text());

    let put_q = send(
        &app,
        axum::http::Request::put("/api/v1/datasets/r5leak/stored-queries/has_super")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header("authorization", &admin_hdr)
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({
                    "query": "ASK { <urn:x> a <urn:Super> }",
                    "mcp": true
                }))
                .unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert!(put_q.status.is_success(), "{}", put_q.text());

    let uri = "sparkles://r5leak/queries/has_super/results".to_string();
    // Read twice so the demand cache is warm before the watcher takes its baseline.
    let _cold_prime = modern(
        &app,
        "resources/read",
        json!({"uri": uri}),
        &[("authorization", &reader_hdr)],
    )
    .await;
    let warm = modern(
        &app,
        "resources/read",
        json!({"uri": uri}),
        &[("authorization", &reader_hdr)],
    )
    .await;
    let warm_text = warm.rpc()["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    let warm_json: J = serde_json::from_str(&warm_text).unwrap();
    assert_eq!(warm_json["boolean"], true, "{warm_json}");
    assert!(warm_json.get("reasoning").is_none(), "{warm_json}");
    assert!(warm_json.get("commit").is_none(), "{warm_json}");
    assert!(warm_json.get("elapsedMs").is_none(), "{warm_json}");

    let mcp = McpServer::new(
        state.clone(),
        McpConfig {
            watch_interval: Duration::from_millis(25),
            ..McpConfig::default()
        },
    );
    let reader_grants = state
        .auth
        .as_ref()
        .unwrap()
        .policy()
        .identity_grants(&Identity {
            kind: AuthKind::User,
            name: "defreader".into(),
            display_name: None,
            groups: Vec::new(),
        })
        .unwrap();
    let reader_principal = Principal::new(
        AuthKind::User,
        "defreader",
        Scheme::Basic,
        Access::of(reader_grants),
    );
    let mut watcher = mcp.watcher(
        reader_principal,
        &Watch {
            tools: false,
            resources: false,
            uris: vec![uri.clone()],
        },
    );

    // Commit ONLY to an unreadable named graph, invalidating demand cache tables so the
    // next execution derives cold while the visible ASK answer remains `true`.
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { GRAPH <urn:hidden> { <urn:sec> <urn:p> \"secret\" . } }",
        &Default::default(),
    )
    .unwrap();

    let evt = tokio::time::timeout(Duration::from_millis(250), watcher.next()).await;
    assert!(
        evt.is_err(),
        "hidden-only write under demand reasoning must not trigger a watch notification: {evt:?}"
    );

    let after = modern(
        &app,
        "resources/read",
        json!({"uri": uri}),
        &[("authorization", &reader_hdr)],
    )
    .await;
    let after_text = after.rpc()["result"]["contents"][0]["text"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        after_text, warm_text,
        "restricted demand results resource must be byte-identical across warm and cold runs"
    );
}

/// r4 P3.1: Compact conversation queues (`proposals.{39-byte-role}.{12-hex}.i`) must be
/// classified as `kind == "inbox"` across inbox listing, single-branch review, and pending
/// review output, even when the role name contains `"consolidat"`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo21_r5_p3_1_compact_conversation_queue_review_kind_is_inbox() {
    let long_role = "consolidator-agent-role-0123456789abcde";
    assert_eq!(long_role.len(), 39);
    let branch_pattern = format!("proposals.{long_role}.*");
    let hash = |u: &str| hash_password_with(&format!("{u}-pw"), 8, 1, 1).unwrap();
    let s = build(Fixture {
        mcp: Some(vec!["--mcp-allow-update", "--mcp-profile", "all"]),
        extra: format!(
            r#"
[roles."{long_role}"]
[[roles."{long_role}".grants]]
dataset = "r5inbox"
branches = ["main", "{branch_pattern}"]
level = "write"

[[users]]
name = "reviewer"
password = "{reviewer}"
datasets = {{ "r5inbox" = "admin" }}

[[users]]
name = "longagent"
password = "{agent}"
roles = ["{long_role}"]
"#,
            reviewer = hash("reviewer"),
            agent = hash("longagent"),
        ),
        ..Default::default()
    });
    let state = s.state.clone();
    let ds = state.attach("r5inbox", DbType::Persistent, None).unwrap();
    let app = s.app.clone();
    let reviewer_hdr = b("reviewer");
    let agent_hdr = b("longagent");

    // Configure memory settings with `conversationFacts: "review"` for the 39-byte role.
    let patch_mem = send(
        &app,
        axum::http::Request::patch("/api/v1/datasets/r5inbox/settings/memory")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .header("authorization", &reviewer_hdr)
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({
                    "agents": {
                        long_role: {
                            "conversationFacts": "review"
                        }
                    }
                }))
                .unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert!(patch_mem.status.is_success(), "{}", patch_mem.text());

    // Seed `rdfs:comment` so `assert_facts` accepts it as a known predicate.
    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA { <urn:init> <http://www.w3.org/2000/01/rdf-schema#comment> \"init\" }",
        &Default::default(),
    )
    .unwrap();

    // Submit conversation facts via `assert_facts` as the 39-byte-role agent.
    let res = tool(
        &app,
        "assert_facts",
        json!({
            "dataset": "r5inbox",
            "graph": "https://example.org/sessions/longagent",
            "allowUnknownIris": true,
            "facts": [{
                "s": "<urn:e:compact>",
                "p": "<http://www.w3.org/2000/01/rdf-schema#comment>",
                "o": "\"held for review\""
            }]
        }),
        &[("authorization", &agent_hdr)],
    )
    .await;
    assert_eq!(res["isError"], false, "{res}");

    let branches = ds.store.branches().unwrap();
    let queue = branches
        .iter()
        .find(|b| b.name.starts_with(&format!("proposals.{long_role}.")))
        .expect("compact queue branch must exist");
    assert!(
        queue.name.ends_with(".i") && queue.name.len() <= 64,
        "expected compact .i queue branch <= 64 bytes, got {:?}",
        queue.name
    );
    assert_eq!(
        queue
            .scratch
            .as_ref()
            .and_then(|s| s.review_queue.as_ref())
            .map(|q| q.kind.as_str()),
        Some("conversationFacts")
    );

    // 1. Inbox listing (`GET /api/v1/datasets/{ds}/memory/inbox`) classifies the branch as `inbox`.
    let inbox_r = send(
        &app,
        axum::http::Request::get("/api/v1/datasets/r5inbox/memory/inbox")
            .header("authorization", &reviewer_hdr)
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(inbox_r.status, StatusCode::OK, "{}", inbox_r.text());
    let inbox_branches = inbox_r.json()["branches"].as_array().unwrap().clone();
    let inbox_entry = inbox_branches
        .iter()
        .find(|b| b["name"] == queue.name)
        .unwrap_or_else(|| {
            panic!(
                "queue {} missing from inbox: {inbox_branches:?}",
                queue.name
            )
        });
    assert_eq!(
        inbox_entry["kind"], "inbox",
        "inbox listing misclassified compact queue: {inbox_entry}"
    );

    // 2. Single-branch review (`GET /api/v1/datasets/{ds}/memory/review/{name}`) classifies the branch as `inbox`.
    let branch_rev = send(
        &app,
        axum::http::Request::get(format!(
            "/api/v1/datasets/r5inbox/memory/review/{}",
            queue.name
        ))
        .header("authorization", &reviewer_hdr)
        .body(axum::body::Body::empty())
        .unwrap(),
    )
    .await;
    assert_eq!(branch_rev.status, StatusCode::OK, "{}", branch_rev.text());
    let branch_rev_json = branch_rev.json();
    assert_eq!(
        branch_rev_json["kind"], "inbox",
        "branch review misclassified compact queue: {branch_rev_json}"
    );

    // 3. Pending review resource (`sparkles://{ds}/memory/review`) classifies the branch as `inbox`.
    let pending = modern(
        &app,
        "resources/read",
        json!({"uri": "sparkles://r5inbox/memory/review"}),
        &[("authorization", &reviewer_hdr)],
    )
    .await;
    let pending_json: J = serde_json::from_str(
        pending.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert!(
        pending_json["kinds"].get("inbox").is_some(),
        "pending review must count compact queue under `inbox`: {pending_json}"
    );
    assert!(
        pending_json["kinds"].get("consolidation").is_none()
            && pending_json["kinds"].get("proposal").is_none(),
        "pending review must not misclassify compact inbox queue: {pending_json}"
    );
    let pending_branch = pending_json["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["name"] == queue.name)
        .unwrap_or_else(|| {
            panic!(
                "queue {} missing from pending review: {pending_json}",
                queue.name
            )
        });
    assert_eq!(
        pending_branch["kind"], "inbox",
        "pending review branch entry misclassified compact queue: {pending_branch}"
    );
}

/// r5 P1.1: `sample_query_config` must drop `ds.read_reasoning()` before sampling RDFS
/// (and sample RDFS directly without `Dataset::query_options()`) so concurrent reasoning
/// publication cannot deadlock stored-query watch polling.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo21_r6_p1_1_stored_query_poll_does_not_deadlock_concurrent_reasoning_publish() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::mpsc;

    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    crate::mcp::http::set_conf(&st, Some(conf(&st, &["--mcp-allow-update"]))).unwrap();
    let state = Arc::new(st);
    let ds = state.attach("r6deadlock", DbType::Memory, None).unwrap();
    let app = crate::http::router(state.clone());

    sparkles::sparql::update::update(
        &ds.store,
        &format!(
            "INSERT DATA {{
                <urn:x> a <urn:Sub> .
                GRAPH <{}> {{ <urn:x> a <urn:Super> . }}
            }}",
            sparkles::reasoning::INFERRED_GRAPH
        ),
        &Default::default(),
    )
    .unwrap();
    let head = ds.store.head_commit().seq;

    let put_q = send(
        &app,
        axum::http::Request::put("/api/v1/datasets/r6deadlock/stored-queries/has_super")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({
                    "query": "ASK { <urn:x> a <urn:Super> }",
                    "mcp": true
                }))
                .unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert!(put_q.status.is_success(), "{}", put_q.text());

    let uri = "sparkles://r6deadlock/queries/has_super/results".to_string();

    // Inject a concurrent `set_reasoning` publication inside `sample_query_config` right
    // after reading the reasoning record and before reading RDFS. Under the r5 recursive
    // read-lock bug, `record` was still held here so `set_reasoning` blocked forever and
    // `query_options()` deadlocked behind the queued writer.
    let fired = Arc::new(AtomicBool::new(false));
    let published = Arc::new(AtomicBool::new(false));
    let ds_hook = ds.clone();
    let fired_hook = Arc::clone(&fired);
    let published_hook = Arc::clone(&published);
    let _hook = crate::mcp::notify::install_after_reasoning_sample(
        ds.store.owner_dataset_id(),
        move || {
            if fired_hook.swap(true, Ordering::AcqRel) {
                return;
            }
            let ds_writer = ds_hook.clone();
            let (done_tx, done_rx) = mpsc::channel::<Result<(), String>>();
            let writer = std::thread::spawn(move || {
                let res = ds_writer
                    .set_reasoning(Some(sparkles::reasoning::ReasoningRecord {
                        profile: "rdfs".into(),
                        inferred: 1,
                        commit: Some(head),
                        ..Default::default()
                    }))
                    .map_err(|e| e.to_string());
                let _ = done_tx.send(res);
            });
            let res = done_rx
                .recv_timeout(Duration::from_secs(2))
                .expect("concurrent set_reasoning must not deadlock with sample_query_config");
            res.expect("set_reasoning must succeed");
            writer.join().unwrap();
            published_hook.store(true, Ordering::Release);
        },
    );

    let mcp = McpServer::new(
        state.clone(),
        McpConfig {
            watch_interval: Duration::from_millis(25),
            ..McpConfig::default()
        },
    );
    let mut watcher = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::task::spawn_blocking(move || {
            mcp.watcher(
                Principal::local(),
                &Watch {
                    tools: false,
                    resources: false,
                    uris: vec![uri.clone()],
                },
            )
        }),
    )
    .await
    .expect("watcher initialization must not deadlock")
    .unwrap();
    assert!(fired.load(Ordering::Acquire), "hook must have fired");
    assert!(
        published.load(Ordering::Acquire),
        "concurrent reasoning publication must have completed"
    );
    drop(_hook);

    // Clearing the record at the same head still wakes the live watcher cleanly.
    ds.set_reasoning(None).unwrap();
    let evt = tokio::time::timeout(Duration::from_secs(3), watcher.next())
        .await
        .expect("watcher must observe subsequent reasoning clear");
    assert_eq!(
        evt,
        Change::Updated("sparkles://r6deadlock/queries/has_super/results".into())
    );
}

/// r5 P2.1: A -> B -> A configuration transitions between sampling, options/demand
/// construction, and post-query verification must never cache B's result under A's key.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo21_r6_p2_1_stored_query_watch_rejects_aba_config_race() {
    use std::sync::atomic::{AtomicBool, Ordering};

    // Part A: `aggregate_errors` Spec -> Jena -> Spec across options construction and
    // post-query verification.
    {
        let dir = tempfile::tempdir().unwrap();
        let st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        crate::mcp::http::set_conf(&st, Some(conf(&st, &["--mcp-allow-update"]))).unwrap();
        let state = Arc::new(st);
        let ds = state.attach("r6aba_agg", DbType::Memory, None).unwrap();
        let app = crate::http::router(state.clone());

        sparkles::sparql::update::update(
            &ds.store,
            "INSERT DATA { <urn:s> <urn:item> <urn:i1>, <urn:i2> . <urn:i1> <urn:val> 10 . }",
            &Default::default(),
        )
        .unwrap();
        // Start under Jena (`MAX` over [10, unbound] is unbound; under Spec it is 10).
        ds.store
            .set_aggregate_errors_setting(Some(sparkles::sparql::AggregateErrors::Jena))
            .unwrap();

        let put_q = send(
            &app,
            axum::http::Request::put("/api/v1/datasets/r6aba_agg/stored-queries/max_err")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    serde_json::to_vec(&json!({
                        "query": "SELECT (MAX(?x) AS ?m) WHERE { <urn:s> <urn:item> ?item . OPTIONAL { ?item <urn:val> ?x } }",
                        "mcp": true
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await;
        assert!(put_q.status.is_success(), "{}", put_q.text());

        let uri = "sparkles://r6aba_agg/queries/max_err/results".to_string();
        let mcp = McpServer::new(
            state.clone(),
            McpConfig {
                watch_interval: Duration::from_millis(25),
                ..McpConfig::default()
            },
        );
        // Baseline cached under Jena (`?m` unbound).
        let mut watcher = mcp.watcher(
            Principal::local(),
            &Watch {
                tools: false,
                resources: false,
                uris: vec![uri.clone()],
            },
        );

        let before_fired = Arc::new(AtomicBool::new(false));
        let verify_fired = Arc::new(AtomicBool::new(false));
        let ds_before = ds.clone();
        let ds_verify = ds.clone();
        let before_flag = Arc::clone(&before_fired);
        let verify_flag = Arc::clone(&verify_fired);
        let _hooks = crate::mcp::notify::install_watch_query_config_hooks(
            ds.store.owner_dataset_id(),
            "max_err",
            Some(Arc::new(move || {
                if !before_flag.swap(true, Ordering::AcqRel) {
                    // After sampling `Spec` (A), flip to `Jena` (B) before options build.
                    ds_before
                        .store
                        .set_aggregate_errors_setting(Some(sparkles::sparql::AggregateErrors::Jena))
                        .unwrap();
                }
            })),
            Some(Arc::new(move || {
                if !verify_flag.swap(true, Ordering::AcqRel) {
                    // Restore `Spec` (A) before post-query verification.
                    ds_verify
                        .store
                        .set_aggregate_errors_setting(Some(sparkles::sparql::AggregateErrors::Spec))
                        .unwrap();
                }
            })),
        );

        // Switch steady setting to `Spec` (A, where `MAX` yields `10`). The first poll
        // hits the A -> B -> A race, must reject caching, and the next tick at steady
        // `Spec` must emit `Change::Updated`.
        ds.store
            .set_aggregate_errors_setting(Some(sparkles::sparql::AggregateErrors::Spec))
            .unwrap();

        let evt = tokio::time::timeout(Duration::from_secs(3), watcher.next())
            .await
            .expect("watcher must recover from aggregate_errors A -> B -> A race and notify");
        assert_eq!(evt, Change::Updated(uri));
        assert!(before_fired.load(Ordering::Acquire));
        assert!(verify_fired.load(Ordering::Acquire));
    }

    // Part B: `query_reasoning` A -> B -> A race across `apply_demand` and post-query
    // verification (where `apply_demand` actually executes under B while the post-query
    // sample sees A again).
    {
        let dir = tempfile::tempdir().unwrap();
        let st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        crate::mcp::http::set_conf(&st, Some(conf(&st, &["--mcp-allow-update"]))).unwrap();
        let state = Arc::new(st);
        let ds = state.attach("r6aba_dem", DbType::Memory, None).unwrap();
        let app = crate::http::router(state.clone());

        sparkles::sparql::update::update(
            &ds.store,
            "PREFIX rdfs: <http://www.w3.org/2000/01/rdf-schema#>
             INSERT DATA { <urn:Sub> rdfs:subClassOf <urn:Super> . <urn:x> a <urn:Sub> . }",
            &Default::default(),
        )
        .unwrap();

        let setting_a = sparkles::reasoning::QuerySetting {
            default: Some("demand".into()),
            profile: Some("rdfs".into()),
            ..Default::default()
        };
        let setting_b = sparkles::reasoning::QuerySetting {
            default: Some("demand".into()),
            profile: Some("rules".into()),
            rules: Some("[r1: (?s <urn:unrelated> ?o) -> (?s <urn:unrelated2> ?o)]".into()),
            ..Default::default()
        };

        // Start under setting B (ASK = false).
        ds.dataset
            .set_query_reasoning(Some(setting_b.clone()))
            .unwrap();

        let put_q = send(
            &app,
            axum::http::Request::put("/api/v1/datasets/r6aba_dem/stored-queries/has_super")
                .header(axum::http::header::CONTENT_TYPE, "application/json")
                .body(axum::body::Body::from(
                    serde_json::to_vec(&json!({
                        "query": "ASK { <urn:x> a <urn:Super> }",
                        "mcp": true
                    }))
                    .unwrap(),
                ))
                .unwrap(),
        )
        .await;
        assert!(put_q.status.is_success(), "{}", put_q.text());

        let uri = "sparkles://r6aba_dem/queries/has_super/results".to_string();
        let mcp = McpServer::new(
            state.clone(),
            McpConfig {
                watch_interval: Duration::from_millis(25),
                ..McpConfig::default()
            },
        );
        // Baseline cached under setting B (false).
        let mut watcher = mcp.watcher(
            Principal::local(),
            &Watch {
                tools: false,
                resources: false,
                uris: vec![uri.clone()],
            },
        );

        let before_fired = Arc::new(AtomicBool::new(false));
        let verify_fired = Arc::new(AtomicBool::new(false));
        let ds_before = ds.clone();
        let ds_verify = ds.clone();
        let before_flag = Arc::clone(&before_fired);
        let verify_flag = Arc::clone(&verify_fired);
        let setting_a_restore = setting_a.clone();
        let setting_b_race = setting_b.clone();
        let _hooks = crate::mcp::notify::install_watch_query_config_hooks(
            ds.store.owner_dataset_id(),
            "has_super",
            Some(Arc::new(move || {
                if !before_flag.swap(true, Ordering::AcqRel) {
                    // After sampling A (rdfs -> true), flip to B (unrelated rules -> false)
                    // so `apply_demand` executes with B and returns `false`.
                    ds_before
                        .dataset
                        .set_query_reasoning(Some(setting_b_race.clone()))
                        .unwrap();
                }
            })),
            Some(Arc::new(move || {
                if !verify_flag.swap(true, Ordering::AcqRel) {
                    // Restore A before post-query verification so fingerprint(after) == fingerprint(before),
                    // while `dataset.query_config_revision()` has advanced by 2.
                    ds_verify
                        .dataset
                        .set_query_reasoning(Some(setting_a_restore.clone()))
                        .unwrap();
                }
            })),
        );

        // Switch to setting A (rdfs -> true). Without monotonic revision checks, the first
        // poll would cache B's `false` under A's key and never emit an update.
        ds.dataset.set_query_reasoning(Some(setting_a)).unwrap();

        let evt = tokio::time::timeout(Duration::from_secs(3), watcher.next())
            .await
            .expect("watcher must reject demand A -> B -> A race and notify on steady A");
        assert_eq!(evt, Change::Updated(uri));
        assert!(before_fired.load(Ordering::Acquire));
        assert!(verify_fired.load(Ordering::Acquire));
    }
}

/// r6 P2.1: Replacing RDFS schemas twice between stored-query watch polls at the same
/// data head must invalidate the same-head cursor shortcut (even if the `Arc` heap
/// address is reused) and emit an update when the deterministic ASK result flips, while
/// unchanged RDFS/config continues to hit the same-head shortcut without spurious updates.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn demo21_r7_p2_1_stored_query_watch_detects_double_rdfs_replacement_at_same_head() {
    use sparkles::reasoning::{ReasoningRecord, rdfs::NewSchema};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = tempfile::tempdir().unwrap();
    let st = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
    crate::mcp::http::set_conf(&st, Some(conf(&st, &["--mcp-allow-update"]))).unwrap();
    let state = Arc::new(st);
    let ds = state.attach("r7rdfs", DbType::Memory, None).unwrap();
    let app = crate::http::router(state.clone());

    sparkles::sparql::update::update(
        &ds.store,
        "INSERT DATA {
            <urn:s> a <urn:Sub> .
            GRAPH <urn:one> { <urn:Sub> <http://www.w3.org/2000/01/rdf-schema#subClassOf> <urn:Super> . }
        }",
        &Default::default(),
    )
    .unwrap();

    ds.set_reasoning(Some(ReasoningRecord {
        profile: "rdfs".into(),
        ..Default::default()
    }))
    .unwrap();
    ds.dataset
        .reasoning()
        .rdfs()
        .set(NewSchema::Graph("urn:one".into()))
        .unwrap();

    let put_q = send(
        &app,
        axum::http::Request::put("/api/v1/datasets/r7rdfs/stored-queries/has_super")
            .header(axum::http::header::CONTENT_TYPE, "application/json")
            .body(axum::body::Body::from(
                serde_json::to_vec(&json!({
                    "query": "ASK { <urn:s> a <urn:Super> }",
                    "mcp": true
                }))
                .unwrap(),
            ))
            .unwrap(),
    )
    .await;
    assert!(put_q.status.is_success(), "{}", put_q.text());

    let uri = "sparkles://r7rdfs/queries/has_super/results".to_string();

    // Confirm baseline ASK result is `true` under schema graph `urn:one`.
    let initial_read = modern(&app, "resources/read", json!({"uri": uri}), &[]).await;
    let initial_json: J = serde_json::from_str(
        initial_read.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(initial_json["boolean"], true, "{initial_json}");

    let mcp = McpServer::new(
        state.clone(),
        McpConfig {
            watch_interval: Duration::from_millis(25),
            ..McpConfig::default()
        },
    );
    let mut watcher = mcp.watcher(
        Principal::local(),
        &Watch {
            tools: false,
            resources: false,
            uris: vec![uri.clone()],
        },
    );

    // Count actual query evaluations (only reached when the same-head shortcut is bypassed).
    let eval_count = Arc::new(AtomicUsize::new(0));
    let eval_counter = Arc::clone(&eval_count);
    let _hooks = crate::mcp::notify::install_watch_query_config_hooks(
        ds.store.owner_dataset_id(),
        "has_super",
        Some(Arc::new(move || {
            eval_counter.fetch_add(1, Ordering::AcqRel);
        })),
        None,
    );

    // Unchanged head and unchanged RDFS/config must hit the same-head shortcut cleanly
    // across multiple poll ticks with zero re-evaluations and no spurious notifications.
    let idle = tokio::time::timeout(Duration::from_millis(150), watcher.next()).await;
    assert!(
        idle.is_err(),
        "unchanged RDFS/config must not emit a spurious notification: {idle:?}"
    );
    assert_eq!(
        eval_count.load(Ordering::Acquire),
        0,
        "unchanged RDFS/config at the same head must hit the same-head cursor shortcut"
    );

    // Replace RDFS schemas twice between polls without advancing the data head, flipping
    // the deterministic ASK result from `true` to `false`.
    let head_before = ds.store.head_commit().seq;
    let rev_before = ds.dataset.query_config_revision();
    ds.dataset
        .reasoning()
        .rdfs()
        .set(NewSchema::Graph("urn:two".into()))
        .unwrap();
    ds.dataset
        .reasoning()
        .rdfs()
        .set(NewSchema::Graph("urn:tri".into()))
        .unwrap();
    assert_eq!(ds.store.head_commit().seq, head_before);
    assert_eq!(ds.dataset.query_config_revision(), rev_before + 2);

    let evt = tokio::time::timeout(Duration::from_secs(3), watcher.next())
        .await
        .expect("watcher must detect double RDFS replacement at the same head and notify");
    assert_eq!(evt, Change::Updated(uri.clone()));
    let evals_after_flip = eval_count.load(Ordering::Acquire);
    assert!(
        evals_after_flip >= 1,
        "watcher must re-evaluate after double RDFS replacement"
    );

    let after_read = modern(&app, "resources/read", json!({"uri": uri}), &[]).await;
    let after_json: J = serde_json::from_str(
        after_read.rpc()["result"]["contents"][0]["text"]
            .as_str()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(after_json["boolean"], false, "{after_json}");

    // Once steady again at the new revision and same head, idle polls must hit the
    // same-head shortcut again with no re-evaluations or spurious notifications.
    let steady = tokio::time::timeout(Duration::from_millis(150), watcher.next()).await;
    assert!(
        steady.is_err(),
        "steady post-replacement state must not emit a spurious notification: {steady:?}"
    );
    assert_eq!(
        eval_count.load(Ordering::Acquire),
        evals_after_flip,
        "steady post-replacement state must hit the same-head cursor shortcut"
    );

    // Replacing RDFS schemas twice at the same head when the ASK result stays `false`
    // must re-evaluate once, advance the cached cursor revision, and emit no spurious update.
    let rev_before_noop = ds.dataset.query_config_revision();
    ds.dataset
        .reasoning()
        .rdfs()
        .set(NewSchema::Graph("urn:four".into()))
        .unwrap();
    ds.dataset
        .reasoning()
        .rdfs()
        .set(NewSchema::Graph("urn:five".into()))
        .unwrap();
    assert_eq!(ds.store.head_commit().seq, head_before);
    assert_eq!(ds.dataset.query_config_revision(), rev_before_noop + 2);

    let noop = tokio::time::timeout(Duration::from_millis(200), watcher.next()).await;
    assert!(
        noop.is_err(),
        "RDFS replacement with unchanged ASK result must not emit a spurious notification: {noop:?}"
    );
    let evals_after_noop = eval_count.load(Ordering::Acquire);
    assert!(
        evals_after_noop > evals_after_flip,
        "RDFS replacement must invalidate the cursor and re-evaluate even when the result is unchanged"
    );

    let settled = tokio::time::timeout(Duration::from_millis(150), watcher.next()).await;
    assert!(
        settled.is_err(),
        "settled post-noop state must not emit a spurious notification: {settled:?}"
    );
    assert_eq!(
        eval_count.load(Ordering::Acquire),
        evals_after_noop,
        "settled post-noop state must resume hitting the same-head cursor shortcut"
    );
}

const CORE: &str = include_str!("../../../../../testsuite/memory/demo21-core.json");

#[tokio::test(flavor = "multi_thread")]
async fn demo21_e4_template_review_and_visibility() {
    let s = demo_server(vec!["--mcp-allow-update"]);
    let pack: J = serde_json::from_str(CORE).unwrap();
    let admin = "reviewer-claire";
    let worker = "agent-ingester";
    let reader = "public-agent";
    mcp_ok(&s, admin, "sparql_update", json!({"update":pack["setup"]})).await;
    mcp_ok(&s, admin, "sparql_update", json!({"update":r#"INSERT DATA {
        GRAPH <urn:e4:hidden> { <urn:e4:aaa> <http://www.w3.org/2000/01/rdf-schema#label> "Ledger rollout" ;
            <urn:e4:secret> <urn:e4:ledger> . }
    }"#})).await;
    for (name, route, arg) in [
        ("link_entities", "link", &pack["link"]),
        ("shape_template", "template", &pack["template"]),
    ] {
        let mcp = mcp_ok(&s, reader, name, arg.clone()).await;
        let http = http_json(
            &s,
            "POST",
            &format!("/api/v1/datasets/{DS}/memory/{route}"),
            reader,
            Some(arg),
        )
        .await;
        assert_eq!(http.status, StatusCode::OK, "{}", http.text());
        assert_eq!(http.json(), mcp);
        assert!(!mcp.to_string().contains("urn:e4:aaa"));
        if name == "link_entities" {
            assert_eq!(mcp["mentions"][0]["verdict"], "exact");
            assert!(
                mcp["mentions"][0]["candidates"][0]["iri"]
                    .as_str()
                    .unwrap()
                    .contains("ledger")
            );
        }
    }
    for graph in ["urn:e4:hidden", "urn:e4:absent"] {
        let err = mcp_call(&s, reader, "shape_template", json!({"shapesGraph":graph})).await;
        assert_eq!(tool_error(&err), "template-unavailable", "{err}");
    }
    let catalog = mcp_ok(
        &s,
        reader,
        "shape_template",
        json!({"shapesGraph":G_SHAPES}),
    )
    .await;
    assert!(
        catalog["classes"]
            .as_array()
            .unwrap()
            .contains(&json!("urn:x-sparkles:demo:agent-memory:vocab#Service"))
    );
    let example = mcp_ok(
        &s,
        reader,
        "shape_template",
        json!({"shapesGraph":G_SHAPES, "class":"urn:x-sparkles:demo:agent-memory:vocab#Service"}),
    )
    .await;
    assert_eq!(example["example"]["dryRun"], true);
    assert_eq!(example["schema"]["properties"]["facts"]["type"], "array");
    for values in [
        json!({}),
        json!({"urn:e4:instruction":["42"]}),
        json!({"urn:e4:instruction":["\"a\"","\"b\""]}),
        json!({"urn:e4:other":["\"a\""]}),
    ] {
        let mut invalid = pack["template"].clone();
        invalid["values"] = values;
        let err = mcp_call(&s, worker, "shape_template", invalid).await;
        assert_eq!(tool_error(&err), "bad-argument", "{err}");
    }
    let settings = http_json(
        &s,
        "PUT",
        &format!("/api/v1/datasets/{DS}/settings/memory"),
        admin,
        Some(&json!({
            "agents":{"agent-ingester":{"conversationFacts":"review"}}
        })),
    )
    .await;
    assert_eq!(settings.status, StatusCode::OK, "{}", settings.text());
    let before = head(&s, DS);
    let mut draft =
        mcp_ok(&s, worker, "shape_template", pack["template"].clone()).await["assertion"].take();
    assert!(
        draft["facts"]
            .as_array()
            .unwrap()
            .contains(&pack["expected"])
    );
    draft["idempotencyKey"] = pack["key"].clone();
    let preview = mcp_ok(&s, worker, "assert_facts", draft.clone()).await;
    assert_eq!(preview["committed"], false, "{preview}");
    draft["dryRun"] = false.into();
    draft["ifHead"] = preview["head"].clone();
    let held = mcp_ok(&s, worker, "assert_facts", draft.clone()).await;
    assert_eq!(held["committed"], true, "{held}");
    assert_eq!(held["activity"], preview["activity"]);
    let retry = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/memory/facts"),
        worker,
        Some(&draft),
    )
    .await
    .json();
    assert_eq!(retry["alreadyApplied"], true, "{retry}");
    assert_eq!(held["activity"], retry["activity"]);
    let branch = held["branch"].as_str().unwrap();
    mcp_ok(
        &s,
        worker,
        "handoff_branch",
        json!({"name":branch,"to":["user:reviewer-claire"]}),
    )
    .await;
    let mut recall = pack["recall"].clone();
    recall["branch"] = branch.into();
    let pending = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/memory/recall"),
        admin,
        Some(&recall),
    )
    .await
    .json();
    assert!(
        pending["entities"]
            .to_string()
            .contains("Review deployment"),
        "{pending}"
    );
    for dry_run in [true, false] {
        let args = json!({"source":branch, "dryRun":dry_run,
            "expect":{"source":held["commit"],"target":before}});
        let denied = mcp_call(&s, worker, "merge_branch", args.clone()).await;
        assert_eq!(tool_error(&denied), "forbidden", "{denied}");
        let denied = http_json(
            &s,
            "POST",
            &format!("/api/v1/datasets/{DS}/merge"),
            worker,
            Some(&args),
        )
        .await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.text());
        assert_eq!(head(&s, DS), before);
    }
    // Refuse either hop, even when a reviewer staged a real unmarked copy.
    let scratch = "inbox-stage";
    mcp_ok(&s, worker, "create_branch", json!({"name":scratch})).await;
    let branch_head = |name: &str| {
        s.state
            .get(DS)
            .unwrap()
            .store
            .branch_info(name)
            .unwrap()
            .head
            .unwrap()
            .seq
    };
    for (source, target) in [(branch, scratch), (scratch, "main")] {
        let commit = branch_head(source);
        let target_before = branch_head(target);
        for dry in [true, false] {
            let args = json!({"source":source, "target":target, "dryRun":dry,
                "expect":{"source":commit,"target":target_before}});
            let err = mcp_call(&s, worker, "merge_branch", args.clone()).await;
            assert_eq!(tool_error(&err), "forbidden", "{err}");
            let err = http_json(
                &s,
                "POST",
                &format!("/api/v1/datasets/{DS}/merge"),
                worker,
                Some(&args),
            )
            .await;
            assert_eq!(err.status, StatusCode::FORBIDDEN, "{}", err.text());
            let err = http_json(
                &s,
                "POST",
                &format!("/api/v1/datasets/{DS}/cherry-pick?source={source}&branch={target}&commit={commit}"),
                worker,
                Some(&json!({"dryRun":dry})),
            )
            .await;
            assert_eq!(err.status, StatusCode::FORBIDDEN, "{}", err.text());
            assert_eq!(branch_head(target), target_before);
        }
        if target == scratch {
            let preview = mcp_ok(
                &s,
                admin,
                "merge_branch",
                json!({"source":source,"target":target,"dryRun":true}),
            )
            .await;
            let staged = mcp_ok(&s,admin,"merge_branch",json!({"source":source,"target":target,"dryRun":false,"expect":preview["expect"],"squash":true})).await;
            assert_eq!(staged["committed"], true, "{staged}");
            assert!(
                s.state
                    .get(DS)
                    .unwrap()
                    .store
                    .branch_info(scratch)
                    .unwrap()
                    .scratch
                    .unwrap()
                    .review_queue
                    .is_none()
            );
        }
    }
    // A fork would otherwise lose the recorded owner. Refuse creation
    // itself, both under the policy and after only the queue mark remains.
    for removed in [false, true] {
        if removed {
            let reset = http_json(
                &s,
                "PUT",
                &format!("/api/v1/datasets/{DS}/settings/memory"),
                admin,
                Some(&json!({"agents":{}})),
            )
            .await;
            assert_eq!(reset.status, StatusCode::OK, "{}", reset.text());
        }
        let denied = mcp_call(
            &s,
            worker,
            "create_branch",
            json!({"name":"fork-mcp", "from":branch, "at":held["commit"]}),
        )
        .await;
        assert_eq!(tool_error(&denied), "forbidden", "{denied}");
        let denied = http_json(
            &s,
            "POST",
            &format!("/api/v1/datasets/{DS}/branches"),
            worker,
            Some(&json!({"name":"fork-http", "from":branch})),
        )
        .await;
        assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.text());
        for fork in ["fork-http", "fork-mcp"] {
            assert!(s.state.get(DS).unwrap().store.branch_info(fork).is_err());
        }
        let denied = mcp_call(
            &s,
            worker,
            "merge_branch",
            json!({"source":branch,
            "dryRun":false,"expect":{"source":held["commit"],"target":before}}),
        )
        .await;
        assert_eq!(tool_error(&denied), "forbidden", "{denied}");
        assert_eq!(head(&s, DS), before);
    }
    assert_eq!(head(&s, DS), before);
    let preview = mcp_ok(
        &s,
        admin,
        "merge_branch",
        json!({"source":branch,"dryRun":true}),
    )
    .await;
    let approved = mcp_ok(
        &s,
        admin,
        "merge_branch",
        json!({"source":branch,"dryRun":false,"expect":preview["expect"]}),
    )
    .await;
    assert_eq!(approved["committed"], true, "{approved}");
    let accepted = http_json(
        &s,
        "POST",
        &format!("/api/v1/datasets/{DS}/memory/recall"),
        admin,
        Some(&pack["recall"]),
    )
    .await
    .json();
    assert!(
        accepted["citations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["reifier"].is_string())
    );
    assert!(
        accepted["entities"]
            .to_string()
            .contains("Review deployment")
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn demo21_e4_composites_and_scratch_history() {
    let s = demo_server(vec!["--mcp-allow-update"]);
    let user = "reviewer-claire";
    let insert = r#"INSERT DATA {
        <urn:e4:a> <urn:e4:next> <urn:e4:b> ; <urn:e4:vec> "[1,0]"^^<urn:x-sparkles:vector> .
        <urn:e4:b> <urn:e4:next> <urn:e4:c> ; <urn:e4:vec> "[0.8,0.2]"^^<urn:x-sparkles:vector> .
        GRAPH <urn:e4:hidden> { <urn:e4:a> <urn:e4:secret> <urn:e4:c> }
    }"#;
    mcp_ok(&s, user, "sparql_update", json!({"update":insert})).await;
    let at = head(&s, DS);
    let impact = mcp_ok(
        &s,
        user,
        "impact_analysis",
        json!({"source":"urn:e4:a","predicates":["urn:e4:next"]}),
    )
    .await;
    assert_eq!(impact["commit"], at);
    assert!(
        !impact["reachability"]["rows"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{impact}"
    );
    let hits = mcp_ok(
        &s,
        user,
        "recommend",
        json!({"source":"urn:e4:a","vectorPredicate":"urn:e4:vec"}),
    )
    .await;
    assert_eq!(
        hits["recommendations"][0]["connection"]["paths"][0]["length"], 1,
        "{hits}"
    );
    let request = json!({"source":"urn:e4:a","target":"urn:e4:c"});
    let original = mcp_ok(&s, user, "explain_path", request.clone()).await;
    assert_eq!(original["forward"]["paths"][0]["length"], 2, "{original}");
    let mut hidden = request.clone();
    hidden["graph"] = "urn:e4:hidden".into();
    let restricted = mcp_ok(&s, "public-agent", "explain_path", hidden.clone()).await;
    assert!(
        !restricted.to_string().contains("urn:e4:secret"),
        "{restricted}"
    );
    assert_eq!(restricted["forward"]["paths"], json!([]));
    assert_eq!(
        mcp_ok(&s, user, "explain_path", hidden).await["forward"]["paths"][0]["length"],
        1
    );
    mcp_ok(&s, user, "create_branch", json!({"name":"e4-trial"})).await;
    mcp_ok(
        &s,
        user,
        "sparql_update",
        json!({"branch":"e4-trial","update":"INSERT DATA { <urn:e4:a> <urn:e4:next> <urn:e4:c> }"}),
    )
    .await;
    let mut trial = request.clone();
    trial["branch"] = "e4-trial".into();
    assert_eq!(
        mcp_ok(&s, user, "explain_path", trial).await["forward"]["paths"][0]["length"],
        1
    );
    mcp_ok(
        &s,
        user,
        "delete_branch",
        json!({"name":"e4-trial","force":true}),
    )
    .await;
    let mut historical = request;
    historical["atCommit"] = at.into();
    assert_eq!(mcp_ok(&s, user, "explain_path", historical).await, original);
}

// Fixed release boundaries make failures reproducible independently of wall time.
#[tokio::test(flavor = "multi_thread")]
async fn demo21_e4_release_replay() {
    let s = demo_server(vec!["--mcp-allow-update"]);
    let user = "reviewer-claire";
    let pack: J = serde_json::from_str(CORE).unwrap();
    mcp_ok(&s, user, "sparql_update", json!({"update":pack["setup"]})).await;
    let graph = "urn:e4:episodes";
    let fact = |i: usize, text: &str| {
        json!({
            "s":format!("<urn:e4:episode:{i}>"),"p":"<urn:e4:instruction>",
            "o":format!("\"{text} {i}\""),"quote":format!("{text} {i}")
        })
    };
    for release in 0..12 {
        let episodes = release * 200 / 12..(release + 1) * 200 / 12;
        let changes = release * 30 / 12..(release + 1) * 30 / 12;
        let mut update = format!(
            "PREFIX sh: <http://www.w3.org/ns/shacl#> INSERT DATA {{ GRAPH <{G_ENTITIES}> {{"
        );
        for i in episodes.clone() {
            update.push_str(&format!(
                "<urn:e4:episode:{i}> a <urn:e4:Project> ; <urn:e4:release> {release} . "
            ));
        }
        for i in changes {
            update.push_str(&format!(
                "<urn:e4:Shape> sh:property [ sh:path <urn:e4:field:{i}> ; sh:maxCount 1 ] . "
            ));
        }
        update.push_str("} }");
        mcp_ok(&s, user, "sparql_update", json!({"update":update})).await;
        let draft = mcp_ok(&s, user, "shape_template", pack["template"].clone()).await;
        assert_eq!(
            draft["constraints"]["properties"].as_array().unwrap().len(),
            1 + (release + 1) * 30 / 12
        );
        let batch = json!({"graph":graph,"facts":episodes.map(|i| fact(i,"publish")).collect::<Vec<_>>(),
            "idempotencyKey":format!("demo21-release-{release}")});
        let receipt = mcp_ok(&s, user, "assert_facts", batch.clone()).await;
        let retry = mcp_ok(&s, user, "assert_facts", batch).await;
        assert_eq!(retry["activity"], receipt["activity"]);
        assert_eq!(retry["alreadyApplied"], true);
    }
    let original = head(&s, DS);
    let corrections: Vec<_> = (0..20)
        .map(|i| {
            let mut f = fact(i, "hold");
            f["mode"] = "replace".into();
            f
        })
        .collect();
    let revised = mcp_ok(
        &s,
        user,
        "assert_facts",
        json!({
            "graph":graph, "facts":corrections,"idempotencyKey":"demo21-correct"
        }),
    )
    .await;
    assert_eq!(revised["superseded"].as_array().unwrap().len(), 20);
    let withdrawn = mcp_ok(&s, user, "assert_facts", json!({
        "graph":graph,"idempotencyKey":"demo21-withdraw",
        "retract":[{"graph":graph,"s":"<urn:e4:episode:0>","p":"<urn:e4:instruction>","o":"\"hold 0\""}]
    })).await;
    assert_eq!(withdrawn["retracted"].as_array().unwrap().len(), 1);
    for (commit, expected, excluded) in [
        (original, "publish 0", "hold 1"),
        (head(&s, DS), "hold 1", "hold 0"),
    ] {
        let request = json!({"seeds":["urn:e4:episode:0","urn:e4:episode:1"],"hops":0,"graphs":[graph],"atCommit":commit});
        let recalled = http_json(
            &s,
            "POST",
            &format!("/api/v1/datasets/{DS}/memory/recall"),
            user,
            Some(&request),
        )
        .await
        .json();
        assert_eq!(recalled["commit"], commit, "{recalled}");
        let entities = recalled["entities"].to_string();
        assert!(
            entities.contains(expected) && !entities.contains(excluded),
            "{recalled}"
        );
        assert!(
            recalled["citations"]
                .as_array()
                .unwrap()
                .iter()
                .any(|c| c["reifier"].is_string())
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn demo21_e4_triple_protections_apply_before_composition() {
    let user = "restricted-reader";
    let s = build(Fixture {
        mcp: Some(vec![]),
        extra: format!(
            r#"
[[protections]]
name = "private-properties"
dataset = "{DS}"
predicates = ["urn:e4:secret", "http://www.w3.org/ns/shacl#minCount"]

[[users]]
name = "{user}"
password = "{}"
datasets = {{ "{DS}" = "read" }}
"#,
            hash_password_with(&format!("{user}-pw"), 8, 1, 1).unwrap()
        ),
        ..Default::default()
    });
    let ds = s.state.attach(DS, DbType::Memory, None).unwrap();
    let data = r#"
        @prefix sh: <http://www.w3.org/ns/shacl#> .
        <urn:e4:a> <urn:e4:next> <urn:e4:b> ; <urn:e4:secret> <urn:e4:c>, <urn:e4:hidden> .
        <urn:e4:b> <urn:e4:next> <urn:e4:c> .
        <urn:e4:Shape> a sh:NodeShape ; sh:targetClass <urn:e4:Project> ;
            sh:property [ sh:path <urn:e4:instruction> ; sh:minCount 1 ] .
    "#;
    ds.store
        .load(&[Source::from_bytes(
            data.as_bytes().to_vec(),
            oxrdfio::RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    let explanation = mcp_ok(
        &s,
        user,
        "explain_path",
        json!({"source":"urn:e4:a","target":"urn:e4:c"}),
    )
    .await;
    assert_eq!(
        explanation["forward"]["paths"][0]["length"], 2,
        "{explanation}"
    );
    let impact = mcp_ok(&s, user, "impact_analysis", json!({"source":"urn:e4:a"})).await;
    assert!(!impact.to_string().contains("urn:e4:hidden"), "{impact}");
    assert!(!impact.to_string().contains("urn:e4:secret"), "{impact}");
    let hidden = mcp_call(&s, user, "shape_template", json!({"shapesGraph":"default"})).await;
    assert_eq!(tool_error(&hidden), "template-unavailable", "{hidden}");
}

#[tokio::test(flavor = "multi_thread")]
async fn demo21_e4_composites_authorize_query_before_resolving_history() {
    let user = "info-only";
    let s = build(Fixture {
        mcp: Some(vec![]),
        extra: format!(
            r#"
[[users]]
name = "{user}"
password = "{}"
[[users.grants]]
dataset = "{DS}"
level = "read"
endpoints = ["info"]
"#,
            hash_password_with(&format!("{user}-pw"), 8, 1, 1).unwrap()
        ),
        ..Default::default()
    });
    s.state.attach(DS, DbType::Memory, None).unwrap();
    for (name, mut args) in [
        ("impact_analysis", json!({})),
        ("recommend", json!({"vectorPredicate":"urn:e4:vec"})),
        ("explain_path", json!({"target":"urn:e4:b"})),
    ] {
        args["source"] = json!("urn:e4:a");
        args["atCommit"] = json!(50000);
        let denied = mcp_call(&s, user, name, args).await;
        assert_eq!(tool_error(&denied), "forbidden", "{denied}");
        assert!(!denied.to_string().contains("head is"));
    }
}
