//! The description against the route table, its own consistency, its links into
//! `docs/API.md`, and its checked-in copy.

use super::*;
use crate::auth;
use serde_json::{Value as J, json};
use std::collections::{BTreeMap, BTreeSet};

const METHODS: &[&str] = &["get", "head", "post", "put", "delete", "patch", "options"];

fn doc() -> J {
    build("0.0.0")
}

/// `(path, methods)` of the description.
fn described(doc: &J) -> BTreeMap<String, BTreeSet<String>> {
    doc["paths"]
        .as_object()
        .unwrap()
        .iter()
        .map(|(path, item)| {
            let methods = item
                .as_object()
                .unwrap()
                .keys()
                .filter(|k| METHODS.contains(&k.as_str()))
                .map(|k| k.to_ascii_uppercase())
                .collect();
            (path.clone(), methods)
        })
        .collect()
}

/// Every API route of `auth::ROUTES` is described with its methods, and nothing else is.
#[test]
fn paths_match_the_route_table() {
    let doc = doc();
    let described = described(&doc);
    let mut listed = BTreeSet::new();
    for (route, methods) in auth::ROUTES.iter() {
        if UI_ROUTES.contains(route) {
            continue;
        }
        let path = openapi_path(route);
        listed.insert(path.clone());
        let Some(have) = described.get(&path) else {
            panic!(
                "route {route} is not in the OpenAPI description (crates/sparkles-server/src/openapi/paths.rs)"
            );
        };
        let want: BTreeSet<String> = methods.iter().map(|m| m.to_string()).collect();
        assert_eq!(
            have, &want,
            "the methods of {route} differ between auth::ROUTES and the OpenAPI description"
        );
    }
    for path in described.keys() {
        assert!(
            listed.contains(path),
            "the OpenAPI description has {path}, which auth::ROUTES does not list"
        );
    }
}

/// Every `$ref` of `v`, with the JSON pointer of where it occurs.
fn refs<'a>(v: &'a J, at: &str, out: &mut Vec<(String, &'a str)>) {
    match v {
        J::Object(m) => {
            for (k, x) in m {
                if k == "$ref" {
                    out.push((at.to_string(), x.as_str().unwrap()));
                } else {
                    refs(x, &format!("{at}/{k}"), out);
                }
            }
        }
        J::Array(a) => {
            for (i, x) in a.iter().enumerate() {
                refs(x, &format!("{at}/{i}"), out);
            }
        }
        _ => {}
    }
}

fn resolve<'a>(doc: &'a J, r: &str) -> Option<&'a J> {
    doc.pointer(r.strip_prefix('#')?)
}

#[test]
fn document_is_consistent() {
    let doc = doc();
    assert_eq!(doc["openapi"], "3.1.0");
    // every reference resolves
    let mut all = Vec::new();
    refs(&doc, "", &mut all);
    assert!(all.len() > 500, "{}", all.len());
    for (at, r) in &all {
        assert!(resolve(&doc, r).is_some(), "{at}: {r} does not resolve");
    }
    let tags: BTreeSet<&str> = doc["tags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let mut used_tags = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut operations = 0;
    for (path, item) in doc["paths"].as_object().unwrap() {
        let names: Vec<&str> = path
            .split('{')
            .skip(1)
            .map(|s| s.split('}').next().unwrap())
            .collect();
        for (method, o) in item.as_object().unwrap() {
            operations += 1;
            let what = format!("{method} {path}");
            let id = o["operationId"].as_str().expect("operationId");
            assert!(
                id.chars().next().unwrap().is_ascii_lowercase()
                    && id.chars().all(|c| c.is_ascii_alphanumeric()),
                "{what}: operationId {id}"
            );
            assert!(
                ids.insert(id.to_string()),
                "{what}: operationId {id} is used twice"
            );
            let tag = o["tags"][0].as_str().expect("a tag");
            assert!(tags.contains(tag), "{what}: tag {tag} is not defined");
            used_tags.insert(tag);
            assert!(!o["summary"].as_str().unwrap().is_empty(), "{what}");
            let responses = o["responses"].as_object().unwrap();
            if method == "get" && path == "/api/v1/datasets/{ds}/live/ws" {
                assert!(responses.contains_key("101"), "{what} must upgrade");
            } else {
                assert!(
                    responses
                        .keys()
                        .any(|k| k.starts_with('2') || k.starts_with('3')),
                    "{what} has no success response"
                );
            }
            assert!(
                o.get("security")
                    .is_none_or(|s| s.is_array() && *s != doc["security"]),
                "{what}: security"
            );
            assert!(o["x-sparkles-permission"].is_string(), "{what}");
            // parameters: resolved, unique by (name, in), and every path name declared
            let mut seen = BTreeSet::new();
            let mut path_params = BTreeSet::new();
            for p in o["parameters"].as_array().into_iter().flatten() {
                let p = match p.get("$ref") {
                    Some(r) => resolve(&doc, r.as_str().unwrap()).unwrap(),
                    None => p,
                };
                let key = (
                    p["name"].as_str().unwrap().to_string(),
                    p["in"].as_str().unwrap().to_string(),
                );
                assert!(seen.insert(key.clone()), "{what}: parameter {key:?} twice");
                if key.1 == "path" {
                    assert_eq!(p["required"], true, "{what}: {}", key.0);
                    path_params.insert(key.0);
                }
            }
            let want: BTreeSet<String> = names.iter().map(|s| s.to_string()).collect();
            assert_eq!(path_params, want, "{what}: path parameters");
            if let Some(body) = o.get("requestBody") {
                let body = match body.get("$ref") {
                    Some(r) => resolve(&doc, r.as_str().unwrap()).unwrap(),
                    None => body,
                };
                assert!(
                    !body["content"].as_object().unwrap().is_empty(),
                    "{what}: empty request body"
                );
            }
        }
    }
    assert!(operations > 150, "{operations}");
    assert_eq!(used_tags, tags, "a tag has no operation");
    for scheme in doc["components"]["securitySchemes"]
        .as_object()
        .unwrap()
        .keys()
    {
        assert!(
            [
                "basicAuth",
                "apiToken",
                "oidcAccessToken",
                "sessionCookie",
                "csrfToken",
                "cloudflareAccess"
            ]
            .contains(&scheme.as_str())
        );
    }
}

/// Security and the permission follow `auth::need`.
#[test]
fn security_follows_the_need() {
    let doc = doc();
    // with the document's security where the operation has none of its own
    let op = |path: &str, m: &str| {
        let mut o = doc["paths"][path][m].clone();
        if o.get("security").is_none() {
            o["security"] = doc["security"].clone();
        }
        o
    };
    let metrics = op("/$/metrics", "get");
    assert_eq!(metrics["x-sparkles-permission"], "metrics");
    assert!(!metrics["security"].as_array().unwrap().contains(&json!({})));
    let update = op("/{ds}/update", "post");
    assert_eq!(update["x-sparkles-permission"], "write");
    assert!(
        update["security"]
            .as_array()
            .unwrap()
            .contains(&json!({ "sessionCookie": [], "csrfToken": [] }))
    );
    let query = op("/{ds}/sparql", "get");
    assert_eq!(query["x-sparkles-permission"], "read");
    assert!(
        query["security"]
            .as_array()
            .unwrap()
            .contains(&json!({ "sessionCookie": [] }))
    );
    assert!(query["responses"]["404"].is_object());
    let ping = op("/$/ping", "get");
    assert_eq!(ping["x-sparkles-permission"], "public");
    assert_eq!(ping["security"][0], json!({}));
    assert!(ping["responses"]["401"].is_null());
    assert_eq!(
        op("/$/datasets", "post")["x-sparkles-permission"],
        "server-admin"
    );
    assert_eq!(
        op("/api/v1/auth/tokens", "delete")["x-sparkles-permission"],
        "server-admin"
    );
    assert_eq!(
        op("/api/v1/auth/tokens", "get")["x-sparkles-permission"],
        "signed in"
    );
    let approve = op("/api/v1/auth/device/{user_code}/approve", "post");
    assert_eq!(approve["x-sparkles-permission"], "web session");
    assert!(
        !approve["security"]
            .as_array()
            .unwrap()
            .contains(&json!({ "apiToken": [] }))
    );
    assert_eq!(
        op("/api/v1/openapi.json", "get")["x-sparkles-permission"],
        "public"
    );
    assert_eq!(op("/{ds}", "post")["x-sparkles-permission"], "by-operation");
    assert_eq!(
        op("/api/v1/datasets/{ds}/algorithms/runs", "post")["x-sparkles-permission"],
        "by-operation"
    );
}

/// GitHub's anchor of a Markdown heading.
fn slug(heading: &str) -> String {
    heading
        .trim()
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'))
        .map(|c| if c == ' ' { '-' } else { c })
        .collect()
}

/// Every link into `docs/API.md` names a section that exists.
#[test]
fn links_name_sections_of_the_api_reference() {
    let api = include_str!("../../../../docs/API.md");
    let mut anchors = BTreeSet::new();
    let mut fenced = false;
    for line in api.lines() {
        if line.starts_with("```") {
            fenced = !fenced;
        }
        if !fenced && line.starts_with('#') {
            anchors.insert(slug(line.trim_start_matches('#')));
        }
    }
    let doc = to_json(&doc());
    let prefix = format!("{DOCS}#");
    let mut n = 0;
    for part in doc.split(&prefix).skip(1) {
        let anchor = part.split('"').next().unwrap();
        assert!(
            anchors.contains(anchor),
            "docs/API.md has no section #{anchor}"
        );
        n += 1;
    }
    assert!(n > 100, "{n}");
}

/// `docs/openapi.json` is the built document. `SPARKLES_UPDATE_OPENAPI=1` rewrites it.
#[test]
fn checked_in_copy_is_current() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/openapi.json");
    let built = to_json(&doc());
    if std::env::var_os("SPARKLES_UPDATE_OPENAPI").is_some() {
        std::fs::write(path, &built).unwrap();
        return;
    }
    let on_disk = std::fs::read_to_string(path).unwrap_or_default();
    let same = serde_json::from_str::<J>(&on_disk).is_ok_and(|d| d == doc());
    assert!(
        same && on_disk == built,
        "docs/openapi.json is out of date: run `mise run openapi` \
         (SPARKLES_UPDATE_OPENAPI=1 cargo test -p sparkles-server openapi)"
    );
}

/// The YAML form holds the same scalars as the JSON form, line for line where they are
/// scalars of one line (a cheap check without a YAML parser).
#[test]
fn yaml_has_every_operation() {
    let doc = doc();
    let yaml = to_yaml(&doc);
    assert!(yaml.starts_with("components:\n"));
    for (_, item) in doc["paths"].as_object().unwrap() {
        for (_, o) in item.as_object().unwrap() {
            let id = o["operationId"].as_str().unwrap();
            assert!(
                yaml.contains(&format!("operationId: {id}\n")),
                "{id} is missing from the YAML"
            );
        }
    }
    assert!(yaml.contains("openapi: \"3.1.0\"\n"));
}

/// The schema of a provider names every member the model configuration takes, so the
/// web UI's form, which is built from it, offers each of them; and the options of one
/// model are the members a model entry accepts.
#[test]
fn model_settings_schema_matches_the_configuration() {
    let doc = doc();
    let schemas = &doc["components"]["schemas"];
    let provider = &schemas["ModelProviderSettings"];
    let names = |o: &J| -> BTreeSet<String> {
        o["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    };
    let order = |o: &J| -> BTreeSet<String> {
        o["x-sparkles-order"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    let members: BTreeSet<String> = crate::models::PROVIDER_MEMBERS
        .iter()
        .map(|m| m.to_string())
        .collect();
    assert_eq!(names(provider), members);
    assert_eq!(order(provider), members);
    let options = &schemas["ModelOptions"];
    assert_eq!(order(options), names(options));
    // each option is a member a model entry accepts
    let models = r#"{"providers": {"p": {"kind": "local", "models": {"m": OPTS}}}}"#;
    for (k, v) in options["properties"].as_object().unwrap() {
        let sample = match v["type"].as_str() {
            _ if v["enum"].is_array() => v["enum"][0].clone(),
            Some("integer") | Some("number") => json!(4),
            Some("object") => json!({}),
            _ => json!("x"),
        };
        let text = models.replace("OPTS", &json!({ k: sample }).to_string());
        let parsed: serde_json::Result<crate::models::ModelsConfig> = serde_json::from_str(&text);
        assert!(parsed.is_ok(), "{k}: {parsed:?}");
    }
    let tls = &provider["properties"]["tls"];
    let tls_members: BTreeSet<String> = crate::models::TLS_MEMBERS
        .iter()
        .map(|m| m.to_string())
        .collect();
    assert_eq!(names(tls), tls_members);
    let roles = &schemas["ModelsSettings"]["properties"]["roles"];
    let all: BTreeSet<String> = crate::models::Role::ALL
        .iter()
        .map(|r| r.as_str().to_string())
        .collect();
    assert_eq!(names(roles), all);
}

/// The schema of the `notifications` kind names every member the kind takes, so the web
/// UI's form offers each of them, and each channel member applies to exactly the channel
/// types whose configuration accepts it.
#[test]
fn notification_settings_schema_matches_the_configuration() {
    let doc = doc();
    let schemas = &doc["components"]["schemas"];
    let names = |o: &J| -> BTreeSet<String> {
        o["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect()
    };
    let order = |o: &J| -> BTreeSet<String> {
        o["x-sparkles-order"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect()
    };
    let set = |m: &[&str]| -> BTreeSet<String> { m.iter().map(|s| s.to_string()).collect() };
    let kind = &schemas["NotificationsSettings"];
    assert_eq!(names(kind), set(crate::notify::config::MEMBERS));
    assert_eq!(order(kind), names(kind));
    let delivery = &kind["properties"]["delivery"];
    assert_eq!(
        names(delivery),
        set(crate::notify::config::DELIVERY_MEMBERS)
    );
    assert_eq!(
        names(&kind["properties"]["watches"]),
        set(crate::notify::config::WATCH_MEMBERS)
    );
    let channel = &schemas["NotificationChannelSettings"];
    assert_eq!(order(channel), names(channel));
    // a minimal valid channel of each type, to which one member is added
    let base = |t: &str| match t {
        "webhook" => json!({"type": "webhook", "urlSecret": {"secret": "u"}}),
        "ntfy" => json!({"type": "ntfy", "topic": "t"}),
        _ => json!({"type": "email", "host": "h", "from": "a@b.c", "to": ["d@e.f"]}),
    };
    for (member, m) in channel["properties"].as_object().unwrap() {
        if member == "type" {
            continue;
        }
        let kinds: BTreeSet<String> = m["x-sparkles-kinds"]
            .as_array()
            .unwrap_or_else(|| panic!("{member} names no channel types"))
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        let sample = if m["required"] == json!(["secret"]) {
            json!({"secret": "s"})
        } else if m["enum"].is_array() {
            m["enum"][0].clone()
        } else {
            match m["type"].as_str() {
                Some("integer") => json!(2),
                Some("boolean") => json!(true),
                Some("array") => json!(["x@y.z"]),
                _ => json!("https://x.example"),
            }
        };
        for t in ["webhook", "ntfy", "email"] {
            let mut c = base(t);
            c[member] = sample.clone();
            let parsed = crate::notify::config::parse(&json!({ "channels": { "c": c } }));
            assert_eq!(
                parsed.is_ok(),
                kinds.contains(t),
                "{member} on a {t} channel: {parsed:?}"
            );
        }
    }
}

/// What `v` breaks in schema `s`, by the keywords the `notifications` schemas use. A
/// keyword that this check does not know fails the test, so that a new bound is checked
/// too.
fn schema_errors(schemas: &J, s: &J, v: &J, at: &str, out: &mut Vec<String>) {
    let matches = |p: &J, t: &str| regex::Regex::new(p.as_str().unwrap()).unwrap().is_match(t);
    let count = |n: &J| n.as_u64().unwrap() as usize;
    for (k, want) in s.as_object().unwrap() {
        let ok = match k.as_str() {
            "$ref" => {
                let name = want.as_str().unwrap().rsplit('/').next().unwrap();
                schema_errors(schemas, &schemas[name], v, at, out);
                true
            }
            "type" => {
                let is = |t: &J| match t.as_str().unwrap() {
                    "object" => v.is_object(),
                    "array" => v.is_array(),
                    "string" => v.is_string(),
                    "boolean" => v.is_boolean(),
                    "integer" => v.is_i64() || v.is_u64(),
                    "number" => v.is_number(),
                    "null" => v.is_null(),
                    t => panic!("{at}: type {t}"),
                };
                want.as_array()
                    .map_or_else(|| is(want), |a| a.iter().any(is))
            }
            "allOf" => {
                for part in want.as_array().unwrap() {
                    schema_errors(schemas, part, v, at, out);
                }
                true
            }
            "anyOf" => want.as_array().unwrap().iter().any(|part| {
                let mut errors = Vec::new();
                schema_errors(schemas, part, v, at, &mut errors);
                errors.is_empty()
            }),
            "enum" => want.as_array().unwrap().contains(v),
            "required" => want
                .as_array()
                .unwrap()
                .iter()
                .all(|m| v.get(m.as_str().unwrap()).is_some()),
            "properties" => {
                for (m, ps) in want.as_object().unwrap() {
                    if let Some(x) = v.get(m) {
                        schema_errors(schemas, ps, x, &format!("{at}.{m}"), out);
                    }
                }
                true
            }
            "additionalProperties" => {
                let known = |m: &str| s["properties"].get(m).is_some();
                let mut ok = true;
                for (m, x) in v.as_object().into_iter().flatten() {
                    match want {
                        _ if known(m) => {}
                        J::Bool(b) => ok &= *b,
                        _ => schema_errors(schemas, want, x, &format!("{at}.{m}"), out),
                    }
                }
                ok
            }
            "propertyNames" => v
                .as_object()
                .is_none_or(|o| o.keys().all(|m| matches(&want["pattern"], m))),
            "maxProperties" => v.as_object().is_none_or(|o| o.len() <= count(want)),
            "items" => {
                for (i, x) in v.as_array().into_iter().flatten().enumerate() {
                    schema_errors(schemas, want, x, &format!("{at}[{i}]"), out);
                }
                true
            }
            "maxItems" => v.as_array().is_none_or(|a| a.len() <= count(want)),
            "minLength" => v.as_str().is_none_or(|t| t.chars().count() >= count(want)),
            "maxLength" => v.as_str().is_none_or(|t| t.chars().count() <= count(want)),
            "pattern" => v.as_str().is_none_or(|t| matches(want, t)),
            "minimum" => v.as_f64().is_none_or(|n| n >= want.as_f64().unwrap()),
            "exclusiveMinimum" => v.as_f64().is_none_or(|n| n > want.as_f64().unwrap()),
            "maximum" => v.as_f64().is_none_or(|n| n <= want.as_f64().unwrap()),
            // annotations
            "title" | "description" | "default" | "format" | "externalDocs" => true,
            k if k.starts_with("x-sparkles-") => true,
            k => panic!("{at}: this test does not check the keyword {k}"),
        };
        if !ok {
            out.push(format!("{at}: {k}"));
        }
    }
}

/// The schema of the `notifications` kind agrees with the server's validation on the
/// bounds it can express, at both sides of each boundary, and never refuses a value that
/// the server takes.
#[test]
fn notification_settings_schema_agrees_with_the_servers_validation() {
    let doc = doc();
    let schemas = &doc["components"]["schemas"];
    let schema = |v: &J| {
        let mut out = Vec::new();
        schema_errors(schemas, &schemas["NotificationsSettings"], v, "$", &mut out);
        out
    };
    let server = |v: &J| {
        crate::notify::config::parse(v)
            .and_then(|s| s.validate())
            .err()
    };
    // both take the value, or both refuse it
    let same = |v: J, ok: bool| {
        let (a, b) = (server(&v), schema(&v));
        assert_eq!(a.is_none(), ok, "the server on {v}: {a:?}");
        assert_eq!(b.is_empty(), ok, "the schema on {v}: {b:?}");
    };
    // the server refuses the value and the schema cannot say so
    let server_only = |v: J| {
        assert!(server(&v).is_some(), "the server takes {v}");
        assert_eq!(schema(&v), Vec::<String>::new(), "{v}");
    };
    same(json!({}), true);
    same(crate::notify::config::defaults(), true);

    let repeat = |d: &str| json!({ "repeatEvery": d });
    // white space is what Rust trims, in every regex dialect: `\s` differs in ECMAScript
    let pattern = &schemas["NotificationsSettings"]["properties"]["repeatEvery"]["pattern"];
    assert!(!pattern.as_str().unwrap().contains("\\s"), "{pattern}");
    let invisible = "\u{180e}\u{200b}\u{200c}\u{200d}\u{200e}\u{2060}\u{feff}";
    for c in ('\0'..='\u{ffff}')
        .filter(|&c| c.is_whitespace() || c.is_control() || invisible.contains(c))
    {
        for d in [format!("{c}1d"), format!("1{c}d"), format!("1d{c}")] {
            same(repeat(&d), c.is_whitespace());
        }
    }
    for d in [
        "1m",
        "60s",
        "60.0s",
        "90s",
        "12h",
        "1d",
        "2w",
        "1y",
        "0.5d",
        ".5d",
        "1.d",
        "00.50d",
        "010d",
        "+1d",
        "1e3s",
        "1E3s",
        "1e+3s",
        "864e-1h",
        "0.001e6s",
        " 1d ",
        "1 d",
        "\t1\u{a0}d\n",
        "\u{85}1d",
        "1e300d",
    ] {
        same(repeat(d), true);
    }
    for d in [
        "",
        " ",
        "0s",
        "0d",
        "00d",
        "0.0h",
        ".0d",
        "0.d",
        "0e5d",
        "+0d",
        "-1d",
        "-0s",
        "d",
        ".d",
        "1",
        "1.5",
        "1ms",
        "1M",
        "1D",
        "1mo",
        "1d2h",
        "1 2d",
        "1,5d",
        "1_000s",
        "0x10s",
        "e3d",
        "1ed",
        "1e+d",
        "1e1.5d",
        "++1d",
        "+ 1d",
        "1..5d",
        "infd",
        "infinityd",
        "nand",
        "NaNs",
        "١d",
    ] {
        same(repeat(d), false);
    }
    // the shortest interval of 1m and the range of a number are the server's to check
    for d in [
        "59s", "59.999s", "0.5m", "0.0001h", "1e-3m", "1e400d", "1e-400d",
    ] {
        server_only(repeat(d));
    }

    let channels = |c: J| json!({ "channels": { "c": c } });
    let ntfy = |tags: J| channels(json!({ "type": "ntfy", "topic": "t", "tags": tags }));
    let numbered = |n: usize| (0..n).map(|i| format!("t{i}")).collect::<Vec<_>>();
    same(ntfy(json!([])), true);
    same(ntfy(json!(numbered(10))), true);
    same(ntfy(json!(numbered(11))), false);
    for (tag, ok) in [
        ("warning".to_string(), true),
        ("two words".into(), true),
        ("é".into(), true),
        ("x".repeat(64), true),
        ("x".repeat(65), false),
        (String::new(), false),
        ("a,b".into(), false),
        (",".into(), false),
        ("a\nb".into(), false),
        ("a\n".into(), false),
        ("\u{0}".into(), false),
        ("\u{7f}".into(), false),
        ("\u{9f}".into(), false),
        ("\u{a0}".into(), true),
    ] {
        same(ntfy(json!([tag])), ok);
    }
    // the server counts the bytes of a tag, and a schema counts characters
    server_only(ntfy(json!(["é".repeat(33)])));

    let email =
        |to: J| channels(json!({ "type": "email", "host": "h", "from": "a@b.c", "to": to }));
    let mailboxes = |n: usize| (0..n).map(|i| format!("u{i}@x.org")).collect::<Vec<_>>();
    same(email(json!(mailboxes(1))), true);
    same(email(json!(mailboxes(20))), true);
    same(email(json!(mailboxes(21))), false);
    let label = "d".repeat(63);
    let domain = format!("{label}.{label}.{label}");
    let mut addresses = vec![
        ("ops@example.org".to_string(), true),
        ("ops@localhost".into(), true),
        ("a+b.c_d-e/f=g@x-y.org".into(), true),
        ("!#$%&'*+-/=?^_`{|}~@x.org".into(), true),
        (format!("{}@x.org", "l".repeat(64)), true),
        (format!("{}@x.org", "l".repeat(65)), false),
        // 254 and 255 characters
        (format!("{}@{domain}", "l".repeat(62)), true),
        (format!("{}@{domain}", "l".repeat(63)), false),
        ("".into(), false),
        ("ops".into(), false),
        ("@x.org".into(), false),
        ("ops@".into(), false),
        ("ops@@x.org".into(), false),
        ("ops@x@y.org".into(), false),
        ("ops@.org".into(), false),
        ("ops@x.".into(), false),
        ("ops@x..org".into(), false),
        ("ops@x_y.org".into(), false),
        ("ops@é.org".into(), false),
        ("ops@x.org\n".into(), false),
        (" ops@x.org".into(), false),
    ];
    // every ASCII character in the local part and in the domain
    for c in (0u8..128).map(char::from) {
        for a in [format!("a{c}b@x.org"), format!("a@x{c}y.org")] {
            let ok = crate::notify::config::check_address(&a).is_ok();
            addresses.push((a, ok));
        }
    }
    for (a, ok) in addresses {
        same(email(json!([a])), ok);
        same(
            channels(json!({ "type": "email", "host": "h", "from": a, "to": ["d@e.f"] })),
            ok,
        );
    }
    // that a channel without recipients carries watches is a rule over two members
    server_only(email(json!([])));
    same(
        channels(json!({
            "type": "email", "host": "h", "from": "a@b.c", "to": [], "watchers": true
        })),
        true,
    );

    let hook = json!({ "type": "webhook", "url": "https://x.example/h" });
    let many = |n: usize| {
        let m: serde_json::Map<String, J> =
            (0..n).map(|i| (format!("c{i}"), hook.clone())).collect();
        json!({ "channels": m })
    };
    same(many(32), true);
    same(many(33), false);
    for (name, ok) in [
        ("a".to_string(), true),
        ("_a.b-c".into(), true),
        ("n".repeat(128), true),
        ("n".repeat(129), false),
        (String::new(), false),
        (".a".into(), false),
        ("-a".into(), false),
        ("a b".into(), false),
        ("é".into(), false),
    ] {
        same(json!({ "channels": { name: hook } }), ok);
    }
}

#[test]
fn entailment_contracts_preserve_distinct_explanation_requests_and_typed_supports() {
    let doc = doc();
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        schemas["InferenceExplainRequest"]["required"],
        json!(["triple"])
    );
    assert_eq!(schemas["ExplainRequest"]["required"], json!(["query"]));
    assert_eq!(
        doc["paths"]["/api/v1/datasets/{ds}/reasoning/explain"]["post"]["requestBody"]["content"]["application/json"]
            ["schema"]["$ref"],
        "#/components/schemas/InferenceExplainRequest"
    );
    assert_eq!(
        schemas["EntailmentDiff"]["properties"]["sample"]["properties"]["added"]["items"]["$ref"],
        "#/components/schemas/RdfTripleTerms"
    );
    assert_eq!(
        schemas["SupportFact"]["properties"]["triple"]["$ref"],
        "#/components/schemas/RdfTripleTerms"
    );
    assert_eq!(
        schemas["ExplainHypothesis"]["properties"]["inconsistent"]["type"],
        json!(["boolean", "null"])
    );
}

#[test]
fn gone_commit_is_optional_and_never_a_nullable_or_sentinel_sequence() {
    let doc = doc();
    let error = &doc["components"]["schemas"]["Error"];
    assert_eq!(error["properties"]["commit"]["type"], "integer");
    assert_eq!(error["properties"]["at"]["type"], "string");
    assert!(
        !error["required"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "commit")
    );
    assert!(
        doc["components"]["responses"]["Gone"]["description"]
            .as_str()
            .unwrap()
            .contains("omits `commit`")
    );
}

/// A real generated description must preserve the selected baseline contract.
#[test]
fn compatible_with_api_baseline() {
    crate::cli_docs::compatibility::compare_current("http", &doc());
}

#[test]
fn rename_response_uses_a_media_type_and_preserves_its_wire_members() {
    let built = doc();
    let content = &built["paths"]["/api/v1/datasets/{ds}"]["patch"]["responses"]["200"]["content"];
    assert_eq!(content.as_object().unwrap().len(), 1);
    let schema = &content["application/json"]["schema"];
    assert_eq!(schema["type"], "object");
    assert_eq!(schema["required"], json!(["name", "renamedFrom"]));
    assert_eq!(schema["properties"]["name"]["type"], "string");
    assert_eq!(schema["properties"]["renamedFrom"]["type"], "string");
}

#[test]
fn durable_work_openapi_describes_authorization_and_event_payloads() {
    let doc = doc();
    let paths = &doc["paths"];
    for (route, method) in [
        ("/api/v1/datasets/{ds}/jobs/deliveries", "get"),
        ("/api/v1/datasets/{ds}/jobs/deliveries/{id}", "post"),
        ("/api/v1/datasets/{ds}/jobs/recurring", "get"),
        ("/api/v1/datasets/{ds}/jobs/recurring/{name}", "put"),
        ("/api/v1/datasets/{ds}/jobs/recurring/{name}", "post"),
        ("/api/v1/datasets/{ds}/jobs/recurring/{name}", "delete"),
    ] {
        assert_eq!(
            paths[route][method]["x-sparkles-permission"], "admin",
            "{route} {method}"
        );
    }
    let schemas = &doc["components"]["schemas"];
    assert_eq!(
        schemas["JobPublish"]["properties"]["deliveries"]["maxItems"],
        16
    );
    assert!(
        schemas["JobDelivery"]["properties"]
            .get("payload")
            .is_none()
    );
}

/// A run by name documents the GraphQL response, in both media types and for refusals, and
/// a definition may hold its text as `document`.
#[test]
fn stored_graphql_queries_are_described() {
    let doc = doc();
    let graphql = "application/graphql-response+json";
    let conforms = |schema: &J, body: &J| {
        let mut errors = Vec::new();
        schema_errors(&doc["components"]["schemas"], schema, body, "", &mut errors);
        errors.is_empty()
    };
    let refusal = serde_json::json!({ "errors": [{
        "message": "dataset org has no GraphQL schema installed",
        "locations": [{ "line": 1, "column": 3 }],
        "path": ["allPerson", 0],
        "extensions": { "code": "STORED_QUERY_INVALID", "storedQuery": "PeopleNamed" },
    }] });
    let codeless = serde_json::json!({ "errors": [{ "message": "no", "extensions": {} }] });
    let error = serde_json::json!({ "error": "conflict", "code": "head-moved" });
    let budget = serde_json::json!({ "error": "over the budget", "budget": "memory", "limit": 1 });
    let data = serde_json::json!({ "data": null, "errors": [], "extensions": {} });
    for method in ["get", "post"] {
        let responses =
            &doc["paths"]["/api/v1/datasets/{ds}/stored-queries/{name}/run"][method]["responses"];
        let schema =
            |status: &str, media: &str| responses[status]["content"][media]["schema"].clone();
        let ok = schema("200", graphql);
        assert!(conforms(&ok, &data), "{method}");
        let plain = schema("200", "application/json");
        assert!(plain["anyOf"].as_array().unwrap().contains(&ok), "{method}");
        for media in ["application/json", graphql] {
            for status in ["400", "408", "409", "422", "507"] {
                let schema = schema(status, media);
                assert!(conforms(&schema, &refusal), "{method} {status} {media}");
                assert!(!conforms(&schema, &serde_json::json!({ "data": null })));
                assert!(!conforms(&schema, &codeless), "{method} {status} {media}");
                // only plain JSON also carries the error of the other queries
                let other = if status == "507" { &budget } else { &error };
                assert_eq!(conforms(&schema, other), media != graphql);
            }
        }
        // a budget error names its budget
        assert!(!conforms(&schema("507", "application/json"), &error));
    }
    let schemas = &doc["components"]["schemas"];
    for text in ["query", "document"] {
        let definition = serde_json::json!({ "language": "graphql", text: "{ __typename }" });
        let mut errors = Vec::new();
        schema_errors(
            schemas,
            &schemas["StoredQueryInput"],
            &definition,
            "",
            &mut errors,
        );
        assert!(errors.is_empty(), "{text}: {errors:?}");
        assert_eq!(
            schemas["StoredQueryInput"]["properties"][text]["type"],
            "string"
        );
    }
}

/// A stored update runs through the executor of `/{ds}/update`, so the stored POST run
/// declares every query parameter that `/{ds}/update` declares.
#[test]
fn the_stored_post_run_takes_the_update_parameters() {
    let doc = doc();
    let names = |path: &str| -> BTreeSet<String> {
        doc["paths"][path]["post"]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| match p.get("$ref") {
                Some(r) => resolve(&doc, r.as_str().unwrap()).unwrap(),
                None => p,
            })
            .filter(|p| p["in"] == "query")
            .map(|p| p["name"].as_str().unwrap().to_string())
            .collect()
    };
    let update = names("/{ds}/update");
    let stored = names("/api/v1/datasets/{ds}/stored-queries/{name}/run");
    let missing: Vec<_> = update.difference(&stored).collect();
    assert!(missing.is_empty(), "the stored POST run lacks {missing:?}");
}

#[test]
fn change_request_merge_dry_run_is_nullable_boolean() {
    let built = doc();
    let schema = &built["components"]["schemas"]["ChangeRequestMerge"];
    assert_eq!(
        schema["properties"]["dryRun"]["type"],
        json!(["boolean", "null"])
    );
}

#[test]
fn temporal_select_describes_the_request_and_stream_frames() {
    let doc = doc();
    let op = &doc["paths"]["/api/v1/datasets/{ds}/temporal/select"]["post"];
    assert_eq!(
        op["requestBody"]["content"]["application/json"]["schema"]["$ref"],
        "#/components/schemas/TemporalSelectRequest"
    );
    for status in ["400", "404", "408", "410", "413"] {
        assert!(op["responses"][status].is_object(), "{status}");
    }
    let media = &op["responses"]["200"]["content"]["application/x-ndjson"];
    let frame = resolve(&doc, media["schema"]["$ref"].as_str().unwrap()).unwrap();
    assert_eq!(
        frame["oneOf"],
        json!([
            {"$ref":"#/components/schemas/TemporalHeader"},
            {"$ref":"#/components/schemas/TemporalRow"},
            {"$ref":"#/components/schemas/TemporalError"}
        ])
    );
    use sparkles::access::contract::{ValidTimeSelection, VerdictPolicy};
    let candidate = json!({"name":"claims", "version":1, "digest":"digest"});
    let id = uuid::Uuid::nil();
    let policy = VerdictPolicy::OutsideOnly {
        include_unknown: true,
    };
    let request = &doc["components"]["schemas"]["TemporalSelectRequest"];
    let mut body = json!({"datasetId":id, "branchId":id, "at":"head", "profile":1,
        "candidate":candidate, "verdictPolicy":policy});
    let mismatch = sparkles_openapi::mismatch;
    assert!(mismatch(&doc, request, &body, "request").is_some());
    body["validAt"] = json!("2024-01-01T00:00:00Z");
    assert_eq!(mismatch(&doc, request, &body, "request"), None);
    body["validBetween"] = json!(["2024-01-01T00:00:00Z", "2024-01-02T00:00:00Z"]);
    assert!(mismatch(&doc, request, &body, "request").is_some());
    body["validAt"] = J::Null;
    assert_eq!(mismatch(&doc, request, &body, "request"), None);
    for line in [
        json!({"datasetId":id, "branchId":id, "commit":7, "profile":1, "profileDigest":"profile",
            "candidate":candidate, "candidateDigest":"digest", "verdictPolicy":policy,
            "validTime":ValidTimeSelection::Between { start_ms: 0, end_ms: 1 }}),
        json!({"bindings":{"claim":"<urn:c>", "other":null}, "temporalVerdict":"unknown",
            "sourceRevision":null, "interval":null, "reason":null}),
        json!({"status":413, "error":{"error":"temporal result byte limit exceeded"}}),
    ] {
        assert_eq!(mismatch(&doc, frame, &line, "frame"), None);
    }
    let kinds = &doc["components"]["schemas"]["SettingsKind"]["properties"]["kind"]["enum"];
    assert!(kinds.as_array().unwrap().contains(&json!("temporal")));
    assert!(kinds.as_array().unwrap().contains(&json!("backup")));
    let after = &doc["components"]["schemas"]["BackupSettings"]["properties"]["refresh"]["properties"]
        ["notifyAfterFailures"];
    assert_eq!(after["minimum"], 1);
    assert_eq!(
        after["maximum"],
        sparkles_runtime::settings::backup::MAX_NOTIFY_AFTER_FAILURES
    );
}

#[test]
fn agent_request_limits_match_the_memory_tools() {
    let schemas = &doc()["components"]["schemas"];
    let values = &schemas["ShapeTemplateRequest"]["properties"]["values"]["additionalProperties"];
    assert_eq!(values["maxItems"], 500);
    assert_eq!(values["items"]["type"], "string");
    let link = &schemas["LinkEntitiesRequest"]["properties"];
    for name in ["mentions", "graphs", "labelPredicates"] {
        assert_eq!(link[name]["minItems"], 1);
        assert_eq!(link[name]["maxItems"], 20);
    }
    let item = &link["mentions"]["items"];
    assert_eq!(item["additionalProperties"], false);
    let mention = &item["properties"];
    assert_eq!(mention["text"]["minLength"], 1);
    assert_eq!(mention["text"]["maxLength"], 200);
    assert_eq!(mention["types"]["maxItems"], 5);
    assert_eq!(mention["context"]["maxLength"], 500);
}

#[test]
fn alternative_field_constraints_allow_the_server_constraint_members() {
    let doc = doc();
    let schema = &doc["paths"]["/api/v1/datasets/{ds}/forms"]["get"]["responses"]["200"]["content"]
        ["application/json"]["schema"];
    let option = &schema["properties"]["alternatives"]["items"]["properties"]["options"]["items"];
    let constraints = &option["properties"]["fields"]["items"]["properties"]["constraints"];
    assert_eq!(constraints["additionalProperties"], true, "{constraints}");
}
