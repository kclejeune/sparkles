//! Flagship Demo 2.1 (Agent Memory & Reviewed Ontology Evolution, item 462) live
//! cross-surface integration tests over the checked-in `testsuite/memory/agent-memory/`
//! fixture pack and C33 platform controls (approval queue, branch handoff, MCP data-change
//! resources, HTTP/MCP parity, role-scoped hidden-vs-missing equivalence, and append-only
//! ontology migration rollback).

use super::*;
use crate::auth::{Access, Identity, Kind as AuthKind, Principal, Scheme, hash_password_with};
use crate::http::router_tests::auth::{AuthServer, Fixture, b, build, call};
use crate::mcp::notify::{Change, Watch};
use crate::mcp::{McpConfig, McpServer};
use std::collections::BTreeSet;
use std::time::Duration;

const MANIFEST_JSON: &str =
    include_str!("../../../../../../testsuite/memory/agent-memory/manifest.json");
const REPLAY_JSON: &str =
    include_str!("../../../../../../testsuite/memory/agent-memory/data/replay-fixture.json");
const V1_ONTOLOGY: &str =
    include_str!("../../../../../../testsuite/memory/agent-memory/ontology/v1/ops-memory.ttl");
const V1_SHAPES: &str =
    include_str!("../../../../../../testsuite/memory/agent-memory/ontology/v1/shapes.ttl");
const V2_ONTOLOGY: &str =
    include_str!("../../../../../../testsuite/memory/agent-memory/ontology/v2/ops-memory.ttl");
const V2_SHAPES: &str =
    include_str!("../../../../../../testsuite/memory/agent-memory/ontology/v2/shapes.ttl");
const ENTITIES_TTL: &str =
    include_str!("../../../../../../testsuite/memory/agent-memory/data/entities.ttl");
const CLAIMS_TRIG: &str =
    include_str!("../../../../../../testsuite/memory/agent-memory/data/claims-dataset.trig");
const FAILING_CANDIDATE: &str =
    include_str!("../../../../../../testsuite/memory/agent-memory/migration/failing-candidate.ttl");
const REMEDIATION_PATCH: &str =
    include_str!("../../../../../../testsuite/memory/agent-memory/migration/remediation-patch.ttl");
const HANDOVER_TEXT: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/data/sources/handover-2026-01.txt"
);
const RUNBOOK_JSON: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/data/sources/runbook-audit-2026-03.json"
);
const Q01: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/queries/Q01-memory-accepted-retrieval.rq"
);
const Q02: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/queries/Q02-temporal-point-in-time.rq"
);
const Q03: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/queries/Q03-temporal-interval-overlap.rq"
);
const Q04: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/queries/Q04-citation-and-lineage-accuracy.rq"
);
const Q05: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/queries/Q05-conflict-and-lifecycle-audit.rq"
);
const Q06: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/queries/Q06-auth-hidden-vs-missing.rq"
);
const EXP_Q01: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/expected/Q01-memory-accepted-retrieval.json"
);
const EXP_Q04: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/expected/Q04-citation-and-lineage-accuracy.json"
);
const EXP_Q05: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/expected/Q05-conflict-and-lifecycle-audit.json"
);
const EXP_Q06: &str = include_str!(
    "../../../../../../testsuite/memory/agent-memory/expected/Q06-auth-hidden-vs-missing.json"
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
        &format!("/$/evidence/{DS}/settings"),
        "agent-ingester",
        Some(settings),
    )
    .await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.text());

    let ok = http_json(
        s,
        "PUT",
        &format!("/$/evidence/{DS}/settings"),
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
        &format!("/{DS}/claims"),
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
        &format!("/{DS}/claims"),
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
        &format!("/{DS}/claims/review"),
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
        &format!("/{DS}/claims/review"),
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
        &format!("/{DS}/claims/review"),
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
        &format!("/{DS}/claims/withdraw"),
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
        &format!("/{DS}/claims/review"),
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
        &format!("/{DS}/claims"),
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
        &format!("/{DS}/claims/resolve"),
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
        &format!("/{DS}/claims/resolve"),
        "public-agent",
        Some(&hidden_probe),
    )
    .await;
    let pub_missing_http = http_json(
        &s,
        "POST",
        &format!("/{DS}/claims/resolve"),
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
        &format!("/$/memory/{DS}"),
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
        &format!("/$/memory/{DS}/inbox"),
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
        &format!("/$/queries/{DS}/accepted_services"),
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
        &format!("/{DS}/claims"),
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

    // Claire sees the handed-off branch in MCP `resources/read` and HTTP `GET /$/branches/...`.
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
        &format!("/$/branches/{DS}/ontology-v2-migration"),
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
            "/{DS}/diff?from=commit:{head_before_rollback}&to=commit:{pre_v2_commit}&format=patch"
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
        &format!("/$/memory/{DS}"),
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

    // 2. Worker attempts HTTP POST /$/merge/{DS} -> 403 forbidden.
    let http_merge = http_json(
        &s,
        "POST",
        &format!("/$/merge/{DS}"),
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

    // 3. Worker attempts HTTP POST /$/cherry-pick/{DS} -> 403 forbidden.
    let http_pick = http_json(
        &s,
        "POST",
        &format!(
            "/$/cherry-pick/{DS}?source=proposals.agent-ingester.updates&commit={queued_commit}"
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
            "/$/branches/rev/scratch-rev",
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
        "/$/branches/rev/scratch-rev",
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
        "/$/branches/rev/scratch-rev",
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
        "/$/branches/rev/scratch-rev",
        "creator",
        Some(&json!({"sharedWith": ["user:reviewer", " user:reviewer "]})),
    )
    .await;
    assert_eq!(http_ok.status, StatusCode::OK, "{}", http_ok.text());
    assert_eq!(
        http_ok.json()["scratch"]["sharedWith"],
        json!(["user:reviewer"])
    );

    // P1-3: preview succeeds, then creator revokes handoff right before merge publication.
    let preview = tool(
        &s.app,
        "merge_branch",
        json!({"dataset": "rev", "source": "scratch-rev", "dryRun": true}),
        &[("authorization", &b("reviewer"))],
    )
    .await;
    assert_eq!(preview["isError"], false, "{preview}");
    let head_before = ds.store.head_commit().seq;

    let revoker_handle: std::sync::Arc<parking_lot::Mutex<Option<std::thread::JoinHandle<()>>>> =
        std::sync::Arc::new(parking_lot::Mutex::new(None));
    {
        let handle_slot = revoker_handle.clone();
        let ds_for_hook = ds.clone();
        let mut slot = crate::mcp::branches::BEFORE_MERGE_PUBLISH.lock();
        *slot = Some(Box::new(move |target_ds, src_id| {
            // Revoke recipient handoff from a concurrent thread while the merge holds
            // `main`'s write transaction, right before `before_publish` checks live
            // membership. Wait until the table update commits (its trailing `branch_info`
            // finishes once the refused merge releases `main`'s writer lock).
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
            while target_ds
                .store
                .branch_scratch_by_id(src_id)
                .unwrap()
                .flatten()
                .is_some_and(|s| !s.shared_with.is_empty())
            {
                assert!(
                    std::time::Instant::now() < deadline,
                    "timed out waiting for concurrent handoff revocation"
                );
                std::thread::yield_now();
            }
        }));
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
    *crate::mcp::branches::BEFORE_MERGE_PUBLISH.lock() = None;
    if let Some(h) = revoker_handle.lock().take() {
        h.join().expect("revoker thread should finish cleanly");
    }

    assert_eq!(
        merge_res["isError"], true,
        "revoked handoff must refuse merge before commit: {merge_res}"
    );
    assert_eq!(tool_error(&merge_res), "forbidden", "{merge_res}");
    assert_eq!(
        ds.store.head_commit().seq,
        head_before,
        "revoked merge must leave main unchanged"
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
            &format!("/$/queries/{DS}/{qname}"),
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
        &format!("/{DS}/claims"),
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
    let mut qr_before_cmp = qr_before.clone();
    let mut qr_after_cmp = read_res(&qr_uri).await;
    if let Some(obj) = qr_before_cmp.as_object_mut() {
        obj.remove("elapsedMs");
    }
    if let Some(obj) = qr_after_cmp.as_object_mut() {
        obj.remove("elapsedMs");
    }
    assert_eq!(
        g_before, g_after,
        "restricted graph read must be unchanged after hidden commit"
    );
    assert_eq!(
        qr_before_cmp, qr_after_cmp,
        "restricted query read must be unchanged after hidden commit"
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
        "/$/memory/qds",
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
        "/$/branches/qds",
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
