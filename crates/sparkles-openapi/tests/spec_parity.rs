use http::Method;
use serde_json::Value as J;
use sparkles_openapi::{
    DocumentInputs, NotifySpec, RouteNeed, build, evidence_schemas, openapi_path, to_json,
};
use std::collections::BTreeMap;
use std::sync::OnceLock;

const SETTING_KINDS: &[&str] = &[
    "gate",
    "assistant",
    "memory",
    "ingest",
    "prefixes",
    "graphrag",
    "temporal",
    "paths",
    "forms",
    "evidence",
    "index",
    "backup",
    "models",
    "notifications",
    "connections",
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

fn perm_table() -> &'static BTreeMap<(String, String), Option<RouteNeed>> {
    static TABLE: OnceLock<BTreeMap<(String, String), Option<RouteNeed>>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut map = BTreeMap::new();
        for (path, item) in checked_in_doc()["paths"].as_object().unwrap() {
            for (method, op) in item.as_object().unwrap() {
                let perm = op["x-sparkles-permission"].as_str().unwrap();
                let need = match perm {
                    "public" => Some(RouteNeed::Public),
                    "any caller" => Some(RouteNeed::Caller),
                    "signed in" => Some(RouteNeed::Authed),
                    "web session" => Some(RouteNeed::Interactive),
                    "read" => Some(RouteNeed::Dataset("read")),
                    "write" => Some(RouteNeed::Dataset("write")),
                    "admin" => Some(RouteNeed::Dataset("admin")),
                    "metrics" => Some(RouteNeed::Server("metrics")),
                    "server-admin" => Some(RouteNeed::Server("server-admin")),
                    "read or write, by operation" => {
                        let allows_anon =
                            op.get("security").and_then(J::as_array).is_some_and(|a| {
                                a.first().is_some_and(|v| v == &serde_json::json!({}))
                            });
                        if allows_anon {
                            Some(RouteNeed::Caller)
                        } else if method == "get" || method == "head" {
                            Some(RouteNeed::Dataset("read"))
                        } else {
                            Some(RouteNeed::Dataset("write"))
                        }
                    }
                    other => panic!("unexpected permission {other:?} on {method} {path}"),
                };
                map.insert((path.clone(), method.clone()), need);
            }
        }
        map
    })
}

fn need_of(route: &str, method: &Method) -> Option<RouteNeed> {
    let key = (openapi_path(route), method.as_str().to_ascii_lowercase());
    perm_table().get(&key).copied().flatten()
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
fn openapi_document_matches_checked_in_spec_byte_for_byte() {
    let doc = build(&DocumentInputs {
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
        need_of,
    });
    if let Some(diff) = first_diff(checked_in_doc(), &doc, "") {
        panic!("OpenAPI JSON diverged from docs/openapi.json:\n{diff}");
    }
    assert_eq!(
        to_json(&doc),
        checked_in_text(),
        "pretty-printed OpenAPI JSON bytes diverged from docs/openapi.json"
    );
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
    for path in ["/{ds}/sparql", "/{ds}/explain", "/{ds}/queries/{name}"] {
        for method in ["get", "post"] {
            let params = doc["paths"][path][method]["parameters"].as_array().unwrap();
            let mode = if path == "/{ds}/sparql" {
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
