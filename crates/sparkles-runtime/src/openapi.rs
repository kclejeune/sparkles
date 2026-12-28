//! The OpenAPI 3.1 HTTP endpoint adapter (`/api/v1/openapi.json`, `/api/v1/openapi.yaml`),
//! delegating specification construction to [`sparkles_openapi`].

use crate::auth::{self, Need, ServerPerm};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde_json::Value as J;
use sparkles_openapi::{DocumentInputs, NotifySpec, RouteNeed};
use std::sync::OnceLock;

pub use sparkles_openapi::{openapi_path, sorted, to_json, to_yaml};

/// The web UI's routes, which serve HTML and assets rather than the API.
pub const UI_ROUTES: &[&str] = &["/", "/ui", "/ui/", "/ui/{*path}"];

/// Map the server's authorization `Need` to `sparkles_openapi::RouteNeed` for a bare request.
fn need_of(route: &str, method: &Method) -> Option<RouteNeed> {
    let uri = "/x".parse().unwrap();
    auth::need(route, method, &uri, &HeaderMap::new()).map(|need| match need {
        Need::Public => RouteNeed::Public,
        Need::Caller => RouteNeed::Caller,
        Need::Authed => RouteNeed::Authed,
        Need::Interactive => RouteNeed::Interactive,
        Need::Dataset(l) => RouteNeed::Dataset(l.as_str()),
        Need::Server(p) => RouteNeed::Server(p.as_str()),
    })
}

/// The whole document, with `version` as `info.version`.
pub fn build(version: &str) -> J {
    use crate::http::catalog::CATALOG;
    let setting_kinds: Vec<&'static str> = CATALOG
        .dataset_settings
        .keys()
        .map(String::as_str)
        .chain(crate::settings::SERVER_KINDS.iter().map(|kind| kind.name))
        .collect();
    let mut doc = sparkles_openapi::build(&DocumentInputs {
        version,
        setting_kinds: &setting_kinds,
        notify: NotifySpec {
            ntfy_sh: crate::notify::config::NTFY_SH,
            members: crate::notify::config::MEMBERS,
            watch_members: crate::notify::config::WATCH_MEMBERS,
            max_channels: crate::notify::config::MAX_CHANNELS,
            max_recipients: crate::notify::config::MAX_RECIPIENTS,
            max_tags: crate::notify::config::MAX_TAGS,
        },
        max_handoff_recipients: sparkles::branch::MAX_HANDOFF_RECIPIENTS,
        principal_id_pattern: sparkles::branch::PRINCIPAL_ID_PATTERN,
        default_server_admin: ServerPerm::ServerAdmin.as_str(),
        need_of,
    });
    // The schema builders describe wire formats. Bind them by ID so a
    // compatibility spelling cannot silently acquire another policy.
    let paths = doc["paths"].take();
    let sources: std::collections::HashMap<_, _> = paths
        .as_object()
        .unwrap()
        .values()
        .flat_map(|path| path.as_object().unwrap().values())
        .map(|op| (op["operationId"].as_str().unwrap(), op))
        .collect();
    let mut published = serde_json::Map::new();
    for b in &CATALOG.bindings {
        let Some(path) = &b.openapi_path else {
            continue;
        };
        let mut op = sources[b.source.as_deref().unwrap()].clone();
        let a = &CATALOG.actions[&b.action_id];
        op["operationId"] = serde_json::json!(b.operation_id);
        op["x-sparkles-permission"] = a.auth.permission.clone().into();
        op["x-sparkles-action"] = b.action_id.clone().into();
        op["x-sparkles-feature"] = b.feature_gate.clone().into();
        let method = b.method.parse().unwrap();
        let need = need_of(&b.template, &method);
        let security = sparkles_openapi::security(need, &method);
        if security == doc["security"] {
            op.as_object_mut().unwrap().remove("security");
        } else {
            op["security"] = security;
        }
        op["x-sparkles-family"] = b.family.clone().into();
        op["x-sparkles-checks"] = serde_json::json!(a.auth.checks);
        if b.tier == "experimental" {
            op["x-sparkles-experimental"] = true.into();
        }
        if let Some(repr) = &b.representation {
            op["x-sparkles-representation"] = repr.clone();
        }
        if b.action_id == "updateDataset" {
            op["summary"] = "Rename a dataset or change its availability".into();
            op["description"] = "A dataset administrator can set its state. Renaming requires server administration and preserves dataset identity. A grant that covers only one name or an active handle prevents a rename.".into();
            op["responses"]["200"]["description"] =
                "The state was set, or the dataset was renamed. A rename returns both names."
                    .into();
            op["requestBody"] = serde_json::json!({"required":true,"content":{"application/json":{"schema":{"oneOf":[
            {"type":"object","additionalProperties":false,"required":["name"],"properties":{"name":{"type":"string","minLength":1}}},
            {"type":"object","additionalProperties":false,"required":["state"],"properties":{"state":{"enum":["active","offline"]}}}
            ]}}}});
        }
        if b.template == crate::http::catalog::SETTINGS {
            // Keep references inside standard OpenAPI schemas. Each kind
            // identifies its request and response variants by index.
            let mut requests = Vec::new();
            let mut responses = Vec::new();
            let variant = |variants: &mut Vec<J>, schema: &J| {
                if schema.is_null() {
                    return None;
                }
                if let Some(index) = variants.iter().position(|v| v == schema) {
                    return Some(index);
                }
                variants.push(schema.clone());
                Some(variants.len() - 1)
            };
            for (kind, spec) in &CATALOG.dataset_settings {
                if let Some(id) = spec.methods.get(&b.method) {
                    let wire = &spec.wire[&b.method];
                    let source = sources[wire["sourceOperationId"].as_str().unwrap()];
                    // Each kind retains its original success statuses. For example,
                    // clearing write validation returns an empty 204.
                    for status in wire["media"]["response"].as_object().unwrap().keys() {
                        if op["responses"].get(status).is_none() {
                            op["responses"][status] = source["responses"][status].clone();
                        }
                    }
                    let request = &source["requestBody"]["content"]["application/json"]["schema"];
                    let response = if spec.layered {
                        &op["responses"]["200"]["content"]["application/json"]["schema"]
                    } else {
                        &source["responses"]["200"]["content"]["application/json"]["schema"]
                    };
                    op["x-sparkles-kinds"][kind] = serde_json::json!({
                        "action": id,
                        "permission": CATALOG.actions[id].auth.permission,
                        "feature": spec.feature_gate,
                        "requestVariant": variant(&mut requests, request),
                        "responseVariant": variant(&mut responses, response),
                        "media": wire["media"]
                    });
                }
            }
            if !requests.is_empty() {
                op["requestBody"]["content"]["application/json"]["schema"] =
                    serde_json::json!({"anyOf":requests});
            }
            op["responses"]["200"]["content"]["application/json"]["schema"] =
                serde_json::json!({"anyOf":responses});
        }
        let entry = published
            .entry(path)
            .or_insert_with(|| serde_json::json!({}));
        let method = b.method.to_lowercase();
        assert!(entry.get(&method).is_none(), "duplicate {method} {path}");
        entry[method] = op;
    }
    doc["paths"] = published.into();
    doc
}

struct Served {
    json: String,
    yaml: String,
    json_etag: String,
    yaml_etag: String,
}

fn served() -> &'static Served {
    static S: OnceLock<Served> = OnceLock::new();
    S.get_or_init(|| {
        let doc = build(env!("CARGO_PKG_VERSION"));
        let json = to_json(&doc);
        let yaml = to_yaml(&doc);
        let tag = |s: &str| {
            use sha2::Digest;
            let h = sha2::Sha256::digest(s.as_bytes());
            let hex: String = h[..12].iter().map(|b| format!("{b:02x}")).collect();
            format!("\"{hex}\"")
        };
        Served {
            json_etag: tag(&json),
            yaml_etag: tag(&yaml),
            json,
            yaml,
        }
    })
}

fn respond(headers: &HeaderMap, body: &'static str, etag: &str, media: &'static str) -> Response {
    let matches = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .map(|t| t.trim().trim_start_matches("W/"))
                .any(|t| t == etag || t == "*")
        });
    let etag = HeaderValue::from_str(etag).expect("hex etag");
    let common = [
        (header::ETAG, etag),
        (header::CACHE_CONTROL, HeaderValue::from_static("no-cache")),
    ];
    if matches {
        return (StatusCode::NOT_MODIFIED, common).into_response();
    }
    (
        common,
        [(header::CONTENT_TYPE, HeaderValue::from_static(media))],
        body,
    )
        .into_response()
}

/// `GET /api/v1/openapi.json`
pub async fn serve_json(headers: HeaderMap) -> Response {
    let s = served();
    respond(&headers, &s.json, &s.json_etag, "application/json")
}

/// `GET /api/v1/openapi.yaml`
pub async fn serve_yaml(headers: HeaderMap) -> Response {
    let s = served();
    respond(&headers, &s.yaml, &s.yaml_etag, "application/yaml")
}

/// The output of `sparkles openapi`.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum OutputFormat {
    Json,
    Yaml,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn set<'a>(names: impl IntoIterator<Item = &'a str>) -> BTreeSet<String> {
        names.into_iter().map(str::to_owned).collect()
    }

    #[test]
    fn resolved_server_info_describes_config_discovery() {
        let doc = build("test");
        let info = &doc["components"]["schemas"]["ServerInfo"]["properties"];
        assert_eq!(info["locked"]["type"], "array");
        assert_eq!(info["locked"]["items"]["type"], "string");
        let config = &info["capabilities"]["properties"]["config"]["properties"];
        assert_eq!(config["lockConfig"]["type"], "boolean");
        assert_eq!(config["locked"]["items"]["type"], "string");
        for field in ["owners", "operations", "serverSettings", "datasetSettings"] {
            assert_eq!(config[field]["type"], "object", "{field}");
        }
    }

    #[test]
    fn operation_bindings_are_unique_and_authorized() {
        let doc = build("0.0.0");
        let paths = doc["paths"].as_object().unwrap();
        let mut seen = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for &(route, ref methods) in auth::ROUTES.iter() {
            if UI_ROUTES.contains(&route) {
                continue;
            }
            let path = openapi_path(route);
            assert!(seen.insert(path.clone()), "duplicate route {route}");
            let operations = paths
                .get(&path)
                .unwrap_or_else(|| panic!("missing {route}"))
                .as_object()
                .unwrap();
            assert!(!operations.is_empty(), "empty {route}");
            {
                assert_eq!(methods.len(), operations.len(), "{route}");
                assert_eq!(
                    set(methods.iter().copied()),
                    operations
                        .keys()
                        .map(|method| method.to_ascii_uppercase())
                        .collect(),
                    "{route}"
                );
            }
            for (method, operation) in operations {
                let method: Method = method.to_ascii_uppercase().parse().unwrap();
                assert!(
                    need_of(route, &method).is_some(),
                    "unclassified {method} {route}"
                );
                let id = operation["operationId"].as_str().unwrap();
                assert!(
                    !id.is_empty() && ids.insert(id),
                    "invalid or duplicate operation ID {id}"
                );
            }
        }
        assert_eq!(seen, paths.keys().cloned().collect());
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/openapi.json");
        let json = to_json(&doc);
        if std::env::var_os("SPARKLES_UPDATE_OPENAPI").is_some() {
            std::fs::write(path, json).unwrap();
        } else {
            assert_eq!(std::fs::read_to_string(path).unwrap(), json);
        }
    }

    /// The value lists of the description are the runtime's own.
    #[test]
    fn value_lists_match_the_runtime() {
        use crate::governance::Status;
        let doc = build("test");
        let schemas = &doc["components"]["schemas"];
        let values = |schema: &str, member: &str| {
            let list = schemas[schema]["properties"][member]["enum"].as_array();
            let list = list.unwrap_or_else(|| panic!("{schema}.{member} has no enum"));
            set(list.iter().map(|v| v.as_str().unwrap()))
        };

        assert_eq!(
            values("ServerSettingsKind", "kind"),
            set(crate::settings::SERVER_KINDS.map(|k| k.name))
        );
        assert_eq!(
            values("CompactionStatus", "deferred"),
            set(crate::compaction::DEFER_REASONS)
        );

        // a merge, not a PATCH, moves a request to `merged`
        let status = |s: Status| {
            serde_json::to_value(s)
                .unwrap()
                .as_str()
                .unwrap()
                .to_owned()
        };
        let patch = values("ChangeRequestPatch", "status");
        let mut all = patch.clone();
        assert!(all.insert(status(Status::Merged)), "PATCH offers `merged`");
        assert_eq!(
            all,
            [
                Status::Draft,
                Status::Review,
                Status::Merged,
                Status::Rejected
            ]
            .map(status)
            .into()
        );

        let roles = set(crate::models::Role::ALL.map(|r| r.as_str()));
        for schema in ["AssistantSettings", "ModelProviders", "ModelsSettings"] {
            let map = &schemas[schema]["properties"]["roles"];
            let map = map["$ref"].as_str().map_or(map, |r| {
                doc.pointer(r.trim_start_matches('#')).expect("a schema")
            });
            let listed = map["properties"].as_object();
            let listed = listed.unwrap_or_else(|| panic!("{schema}.roles has no members"));
            assert_eq!(set(listed.keys().map(String::as_str)), roles, "{schema}");
        }
    }
}
