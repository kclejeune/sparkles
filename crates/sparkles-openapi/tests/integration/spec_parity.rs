use serde_json::Value as J;
use sparkles_openapi::{DocumentInputs, NotifySpec, build, evidence_schemas, to_json};
use std::collections::BTreeMap;
use std::sync::OnceLock;

const SETTING_KINDS: &[&str] = &[
    "aggregate-errors",
    "assistant",
    "backup",
    "compaction",
    "cypher",
    "describe",
    "evidence",
    "forms",
    "gate",
    "git-sync",
    "graphrag",
    "index",
    "ingest",
    "jobs",
    "memory",
    "ontology-auto",
    "paths",
    "prefixes",
    "quota",
    "rdfs",
    "reason-auto",
    "reason-query",
    "replication",
    "retention",
    "service-cache",
    "temporal",
    "validation",
    "models",
    "notifications",
    "connections",
    "outbound",
    "registries",
];

const NOTIFY_MEMBERS: &[&str] = &[
    "enabled",
    "server",
    "baseUrl",
    "repeatEvery",
    "channels",
    "routes",
    "delivery",
    "watches",
];

const WATCH_MEMBERS: &[&str] = &[
    "maxAncestors",
    "largeCommit",
    "identityMaxAgeDays",
    "batchSecs",
];

const PRINCIPAL_ID_PATTERN: &str = r"^(local|anonymous|(user|token|oidc|proxy|cert):([^\u0000-\u0020\u007f-\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]|[^\u0000-\u0020\u007f-\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000][^\u0000-\u001f\u007f-\u009f]*[^\u0000-\u0020\u007f-\u00a0\u1680\u2000-\u200a\u2028\u2029\u202f\u205f\u3000]))$";

fn checked_in_text() -> &'static str {
    static TEXT: OnceLock<String> = OnceLock::new();
    TEXT.get_or_init(|| {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/openapi.json");
        std::fs::read_to_string(path).expect("read docs/openapi.json")
    })
}

fn checked_in_doc() -> &'static J {
    static DOC: OnceLock<J> = OnceLock::new();
    DOC.get_or_init(|| serde_json::from_str(checked_in_text()).expect("parse docs/openapi.json"))
}

fn first_diff(expected: &J, actual: &J, path: &str) -> Option<String> {
    if expected == actual {
        return None;
    }
    match (expected, actual) {
        (J::Object(e), J::Object(a)) => {
            for (k, ev) in e {
                match a.get(k) {
                    None => return Some(format!("{path}/{k}: missing in actual")),
                    Some(av) => {
                        if let Some(d) = first_diff(ev, av, &format!("{path}/{k}")) {
                            return Some(d);
                        }
                    }
                }
            }
            for k in a.keys() {
                if !e.contains_key(k) {
                    return Some(format!("{path}/{k}: extra in actual"));
                }
            }
            None
        }
        (J::Array(e), J::Array(a)) => {
            if e.len() != a.len() {
                return Some(format!(
                    "{path}: array length mismatch: expected {}, got {}\n  expected: {expected}\n  actual:   {actual}",
                    e.len(),
                    a.len()
                ));
            }
            for (i, (ev, av)) in e.iter().zip(a.iter()).enumerate() {
                if let Some(d) = first_diff(ev, av, &format!("{path}[{i}]")) {
                    return Some(d);
                }
            }
            None
        }
        _ => Some(format!(
            "{path}:\n  expected: {expected}\n  actual:   {actual}"
        )),
    }
}

#[test]
fn schema_builder_matches_published_components_and_operation_sources() {
    // The runtime binds these sources to public paths and supplies authorization.
    // Its operation_bindings_are_unique_and_authorized test checks the final bytes.
    let mut doc = build(&DocumentInputs {
        version: "0.0.0",
        setting_kinds: SETTING_KINDS,
        notify: NotifySpec {
            ntfy_sh: "https://ntfy.sh",
            members: NOTIFY_MEMBERS,
            watch_members: WATCH_MEMBERS,
            max_channels: 32,
            max_recipients: 20,
            max_tags: 10,
        },
        max_handoff_recipients: 16,
        principal_id_pattern: PRINCIPAL_ID_PATTERN,
        default_server_admin: "server-admin",
        need_of: |_, _| None,
    });
    let mut expected = checked_in_doc().clone();
    let published = expected.as_object_mut().unwrap().remove("paths").unwrap();
    let paths = doc.as_object_mut().unwrap().remove("paths").unwrap();
    if let Some(diff) = first_diff(&expected, &doc, "") {
        panic!("OpenAPI JSON diverged from docs/openapi.json:\n{diff}");
    }
    assert_eq!(to_json(&doc), to_json(&expected));
    let mut sources = BTreeMap::new();
    for path in paths.as_object().unwrap().values() {
        for op in path.as_object().unwrap().values() {
            let id = op["operationId"].as_str().unwrap();
            assert!(sources.insert(id, op).is_none(), "duplicate source {id}");
        }
    }
    let catalog: J = serde_json::from_str(include_str!(
        "../../../sparkles-runtime/src/http/operations.json"
    ))
    .unwrap();
    for binding in catalog["bindings"].as_array().unwrap() {
        let Some(path) = binding["openapiPath"].as_str() else {
            continue;
        };
        let method = binding["method"].as_str().unwrap().to_ascii_lowercase();
        let operation = &published[path][&method];
        let source = sources[binding["source"].as_str().unwrap()];
        assert_eq!(
            operation["operationId"], binding["operationId"],
            "{method} {path}"
        );
        assert_eq!(
            operation["parameters"], source["parameters"],
            "{method} {path}"
        );
    }
}

#[test]
fn evidence_schemas_match_document() {
    let ev = evidence_schemas();
    assert_eq!(ev.len(), 24);
    let doc_schemas = checked_in_doc()["components"]["schemas"]
        .as_object()
        .unwrap();
    for (name, schema) in &ev {
        let expected = doc_schemas
            .get(name)
            .unwrap_or_else(|| panic!("evidence schema {name} missing from docs/openapi.json"));
        if let Some(diff) = first_diff(expected, schema, &format!("/evidence/{name}")) {
            panic!("evidence schema diverged:\n{diff}");
        }
    }
}

#[test]
fn query_and_explain_share_sparse_inference_parameters() {
    let doc = checked_in_doc();
    for path in [
        "/{ds}/sparql",
        "/api/v1/datasets/{ds}/sparql",
        "/api/v1/datasets/{ds}/sparql/plan",
        "/api/v1/datasets/{ds}/stored-queries/{name}/run",
    ] {
        for method in ["get", "post"] {
            let params = doc["paths"][path][method]["parameters"].as_array().unwrap();
            let mode = if path.ends_with("/sparql") {
                "queryReasoning"
            } else {
                "queryReasoningCompat"
            };
            for key in [mode, "reasoningProfile", "maxDerived"] {
                let reference = format!("#/components/parameters/{key}");
                assert!(
                    params.iter().any(|p| p["$ref"] == reference),
                    "{method} {path} {key}"
                );
            }
        }
    }
    let params = &doc["components"]["parameters"];
    assert_eq!(
        params["queryReasoningCompat"]["schema"]["oneOf"],
        serde_json::json!([{"type":"boolean"}, params["queryReasoning"]["schema"]])
    );
    let mode = &params["queryReasoningCompat"]["schema"];
    for value in serde_json::json!([
        true,
        false,
        "true",
        "false",
        "materialized",
        "demand",
        "auto"
    ])
    .as_array()
    .unwrap()
    {
        assert!(sparkles_openapi::mismatch(doc, mode, value, "reasoning").is_none());
    }
    assert!(sparkles_openapi::mismatch(doc, mode, &J::from("classify"), "reasoning").is_some());
    assert_eq!(params["maxDerived"]["schema"]["minimum"], 1);
    assert!(
        params["reasoningProfile"]["schema"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s == "owl-ql")
    );
}

#[test]
fn ontology_limits_and_budget_refusals_are_described() {
    let schemas = &checked_in_doc()["components"]["schemas"];
    for field in ["maxOntologyTriples", "classifyMemoryBytes"] {
        assert_eq!(schemas["Limits"]["properties"][field]["type"], "integer");
    }
    assert!(
        schemas["BudgetError"]["allOf"][1]["properties"]["budget"]["enum"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "ontology-size")
    );
}

#[test]
fn reason_requests_can_omit_the_import_limit() {
    let request = &checked_in_doc()["components"]["schemas"]["ReasonRequest"];
    assert!(
        request["required"]
            .as_array()
            .is_none_or(|fields| !fields.iter().any(|f| f == "maxImports"))
    );
    let limit = &request["properties"]["maxImports"];
    assert_eq!(limit["minimum"], 0);
    assert_eq!(limit["maximum"], 1000);
    // The TypeScript generator treats a property with a schema default as required.
    assert!(limit.get("default").is_none());
}

#[test]
fn review_workflows_and_only_their_private_schemas_inherit_experimental_status() {
    use std::collections::BTreeSet;

    fn references<'a>(doc: &'a J, value: &'a J, visited: &mut BTreeSet<&'a str>) {
        match value {
            J::Object(fields) => {
                if let Some(reference) = value["$ref"].as_str().and_then(|r| r.strip_prefix('#'))
                    && visited.insert(reference)
                {
                    references(doc, doc.pointer(reference).unwrap(), visited);
                }
                for child in fields.values() {
                    references(doc, child, visited);
                }
            }
            J::Array(items) => {
                for child in items {
                    references(doc, child, visited);
                }
            }
            _ => {}
        }
    }

    let doc = checked_in_doc();
    let mut review = BTreeSet::new();
    let mut other = BTreeSet::new();
    let mut count = 0;
    for (path, operations) in doc["paths"].as_object().unwrap() {
        if path
            .split('/')
            .any(|part| matches!(part, "change-requests" | "merge-requests"))
        {
            for op in operations.as_object().unwrap().values() {
                assert_eq!(op["x-sparkles-experimental"], true, "{path}");
                count += 1;
            }
            references(doc, operations, &mut review);
        } else {
            references(doc, operations, &mut other);
        }
    }
    assert_eq!(count, 12);
    let private: Vec<_> = review
        .difference(&other)
        .filter(|r| r.starts_with("/components/schemas/"))
        .collect();
    assert_eq!(private.len(), 15);
    for reference in private {
        assert_eq!(
            doc.pointer(reference).unwrap()["x-sparkles-experimental"],
            true,
            "{reference}"
        );
    }
    assert_ne!(
        doc["components"]["schemas"]["MergeRequest"]["x-sparkles-experimental"],
        true
    );
}

#[test]
fn published_instances_have_only_browser_fields() {
    let doc = checked_in_doc();
    let op = &doc["paths"]["/api/v1/server/instances"]["get"];
    assert_eq!(op["operationId"], "getServerInstances");
    assert_eq!(
        op["responses"]["200"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/ServerInstances"
    );
    let schemas = &doc["components"]["schemas"];
    let entry = &schemas["WebInstance"];
    assert_eq!(entry["properties"].as_object().unwrap().len(), 4);
    for key in ["id", "name", "environment", "uiBase"] {
        assert!(
            entry["required"]
                .as_array()
                .unwrap()
                .contains(&J::from(key))
        );
    }
}
