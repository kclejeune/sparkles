//! Editing forms under grants (spec U02 §1 goal 5, A6): a field whose predicate a
//! protection hides from reads is absent, one it protects from writes is read-only, a
//! reader gets a form it cannot save, and a caller limited to some graphs gets checks
//! without the validation results.

use super::*;

const SHAPES: &str = r#"
@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:name "Name" ; sh:minCount 1 ; sh:datatype xsd:string ; sh:order 1 ] ;
  sh:property [ sh:path ex:email ; sh:name "Email" ; sh:maxCount 1 ;
                sh:pattern "^[^@]+@[^@]+\\.[a-z]+$" ; sh:order 2 ] ;
  sh:property [ sh:path ex:worksFor ; sh:name "Works for" ; sh:class ex:Org ; sh:minCount 1 ; sh:order 3 ] ;
  sh:property [ sh:path ex:role ; sh:name "Role" ; sh:in ( "Engineer" "Manager" "Other" ) ; sh:order 4 ] .
"#;

const DATA: &str = r#"
PREFIX ex: <http://example.org/>
INSERT DATA {
  ex:alice a ex:Person ; ex:name "Alice Lima" ; ex:email "alice@example.org" ;
    ex:worksFor ex:acme ; ex:role "Engineer" ; ex:nickname "Al" .
  ex:acme a ex:Org ; ex:name "Acme Corp" .
  ex:bob a ex:Person ; ex:name "Bob" ; ex:worksFor ex:acme .
}"#;

const EX: &str = "http://example.org/";

/// `fadmin` sees everything. `fwriter` writes under the protection of `ex:email`,
/// `fhalf` also reads emails, `freader` only reads, and `fgraph` reads and writes the
/// default graph alone. `fdev` writes the `dev*` branches only, and `fsplit` reads
/// through the query endpoint and writes the default graph through the update endpoint.
/// The protections of patients and of shape descriptions cover no field of Alice's.
fn users() -> String {
    format!(
        r#"
[[protections]]
name = "emails"
dataset = "ppl"
predicates = ["http://example.org/email"]

[[protections]]
name = "patients"
dataset = "ppl"
classes = ["http://example.org/Patient"]

[[protections]]
name = "notes"
dataset = "ppl"
predicates = ["http://www.w3.org/ns/shacl#description"]

[[users]]
name = "fadmin"
password = "{fadmin}"
datasets = {{ ppl = "admin" }}

[[users]]
name = "fwriter"
password = "{fwriter}"
datasets = {{ ppl = "write" }}

[[users]]
name = "fhalf"
password = "{fhalf}"
datasets = {{ ppl = "write" }}
[[users.grants]]
dataset = "ppl"
level = "read"
lifts = ["emails"]

[[users]]
name = "freader"
password = "{freader}"
datasets = {{ ppl = "read" }}

[[users]]
name = "fgraph"
password = "{fgraph}"
[[users.grants]]
dataset = "ppl"
level = "write"
graphs = ["urn:x-arq:DefaultGraph"]
lifts = ["emails"]

[[users]]
name = "fdev"
password = "{fdev}"
[[users.grants]]
dataset = "ppl"
level = "write"
branches = ["dev*"]

[[users]]
name = "fsplit"
password = "{fsplit}"
[[users.grants]]
dataset = "ppl"
level = "read"
endpoints = ["query"]
[[users.grants]]
dataset = "ppl"
level = "write"
graphs = ["urn:x-arq:DefaultGraph"]
endpoints = ["update"]
"#,
        fadmin = user_pw("fadmin"),
        fwriter = user_pw("fwriter"),
        fhalf = user_pw("fhalf"),
        freader = user_pw("freader"),
        fgraph = user_pw("fgraph"),
        fdev = user_pw("fdev"),
        fsplit = user_pw("fsplit"),
    )
}

async fn server() -> AuthServer {
    let s = build_extra(users());
    s.state.attach("ppl", DbType::Persistent, None).unwrap();
    let r = update_as(&s.app, "ppl", &b("fadmin"), DATA).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let cfg = json!({ "mode": "warn", "shapes": { "inline": SHAPES } }).to_string();
    let r = put_json_user(
        &s.app,
        "fadmin",
        "/api/v1/datasets/ppl/settings/validation",
        &cfg,
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    s
}

async fn model(app: &Router, user: &str) -> J {
    let r = get_as(
        app,
        &format!(
            "/api/v1/datasets/ppl/forms?focus={}",
            enc(&format!("{EX}alice"))
        ),
        Some(&b(user)),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{user}: {}", r.text());
    r.json()
}

fn labels(m: &J) -> Vec<String> {
    m["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["label"].as_str().unwrap().to_string())
        .collect()
}

fn field<'a>(m: &'a J, label: &str) -> &'a J {
    m["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["label"] == label)
        .unwrap_or_else(|| panic!("no field {label}: {m}"))
}

async fn post(app: &Router, user: &str, route: &str, body: &J) -> R {
    post_json_user(
        app,
        user,
        &format!("/api/v1/datasets/ppl/forms/{route}"),
        &body.to_string(),
    )
    .await
}

fn name_change() -> J {
    let id = format!("<{EX}name>");
    let old = json!({ "type": "literal", "value": "Alice Lima" });
    json!({
        "focus": format!("{EX}alice"),
        "changes": [{ "field": id, "remove": [old], "add": [{ "type": "literal", "value": "Alice L." }] }],
        "expect": { id: [old] },
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn a6_protected_fields_are_absent_or_read_only() {
    let s = server().await;
    assert_eq!(
        labels(&model(&s.app, "fadmin").await),
        ["Name", "Email", "Works for", "Role"]
    );
    // the protection hides emails from fwriter: no field, and no other property either
    let m = model(&s.app, "fwriter").await;
    assert_eq!(labels(&m), ["Name", "Works for", "Role"]);
    assert!(!m.to_string().contains("alice@example.org"), "{m}");
    assert_eq!(m["editable"], true);
    // the protection of patients depends on the class: Alice's name stays editable
    assert_eq!(field(&m, "Name")["editable"], true, "{m}");
    // fwriter can still save the name
    let r = post(&s.app, "fwriter", "save", &name_change()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    // and cannot name the hidden field
    let id = format!("<{EX}email>");
    let c = json!({
        "focus": format!("{EX}alice"),
        "changes": [{ "field": &id, "add": [{ "type": "literal", "value": "x@example.org" }] }],
        "expect": { &id: [] },
    });
    let r = post(&s.app, "fwriter", "save", &c).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    // fhalf reads emails but may not write them
    let m = model(&s.app, "fhalf").await;
    let email = field(&m, "Email");
    assert_eq!(email["editable"], false);
    assert_eq!(email["reason"], "protected");
    assert_eq!(email["values"][0]["term"]["value"], "alice@example.org");
    let c = json!({
        "focus": format!("{EX}alice"),
        "changes": [{ "field": id, "remove": [{ "type": "literal", "value": "alice@example.org" }] }],
        "expect": { id: [{ "type": "literal", "value": "alice@example.org" }] },
    });
    let r = post(&s.app, "fhalf", "save", &c).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
}

#[tokio::test(flavor = "multi_thread")]
async fn readers_cannot_save_and_limited_callers_get_no_validation() {
    let s = server().await;
    let m = model(&s.app, "freader").await;
    assert_eq!(m["editable"], false);
    assert!(
        m["fields"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["editable"] == false)
    );
    let r = post(&s.app, "freader", "save", &name_change()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    let r = post(&s.app, "freader", "check", &name_change()).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    // a caller limited to the default graph: the check previews, without results
    let r = post(&s.app, "fgraph", "check", &name_change()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let j = r.json();
    assert_eq!(j["validation"]["withheld"], true);
    assert_eq!(j["validation"]["results"], J::Null);
    assert!(j["preview"].get("validation").is_none(), "{j}");
    assert_eq!(j["preview"]["outcome"], "commit");
    let r = post(&s.app, "fgraph", "save", &name_change()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(r.json()["commit"].get("quads").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn shapes_graphs_are_read_under_the_mask() {
    let s = server().await;
    let admin = b("fadmin");
    let shapes = r#"@prefix sh: <http://www.w3.org/ns/shacl#> .
@prefix ex: <http://example.org/> .
ex:PersonShape a sh:NodeShape ; sh:targetClass ex:Person ;
  sh:property [ sh:path ex:name ; sh:name "Name" ; sh:description "a secret note" ] ."#;
    let r = call(
        &s.app,
        "PUT",
        &format!("/ppl/data?graph={}", enc("urn:shapes")),
        &[("authorization", &admin), ("content-type", "text/turtle")],
        shapes,
    )
    .await;
    assert!(r.status.is_success(), "{}", r.text());
    let r = call(
        &s.app,
        "PATCH",
        "/api/v1/datasets/ppl/settings/forms",
        &[
            ("authorization", &admin),
            ("content-type", "application/json"),
        ],
        &json!({ "shapes": "graphs", "graphs": ["urn:shapes"] }).to_string(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let m = model(&s.app, "fadmin").await;
    assert_eq!(field(&m, "Name")["description"], "a secret note", "{m}");
    // the protection of sh:description hides the note from fwriter's form
    let m = model(&s.app, "fwriter").await;
    assert!(!m.to_string().contains("a secret note"), "{m}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_writer_of_some_branches_saves_with_the_branch_in_the_body() {
    let s = server().await;
    let r = call(
        &s.app,
        "POST",
        "/api/v1/datasets/ppl/branches",
        &[
            ("authorization", &b("fadmin")),
            ("content-type", "application/json"),
        ],
        r#"{"name":"dev1"}"#,
    )
    .await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let mut c = name_change();
    let r = post(&s.app, "fdev", "save", &c).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.text());
    c["branch"] = json!("dev1");
    let r = post(&s.app, "fdev", "check", &c).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let r = post(&s.app, "fdev", "save", &c).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(r.json()["branch"], "dev1");
}

#[tokio::test(flavor = "multi_thread")]
async fn update_grants_decide_what_the_form_may_change() {
    let s = server().await;
    let m = model(&s.app, "fsplit").await;
    assert_eq!(m["editable"], true, "{m}");
    assert_eq!(field(&m, "Name")["editable"], true, "{m}");
    assert_ne!(field(&m, "Name")["values"][0]["readOnly"], true, "{m}");
    let r = post(&s.app, "fsplit", "save", &name_change()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
}

#[tokio::test(flavor = "multi_thread")]
async fn reviewed_forms_check_unscoped_heads_and_scoped_skos_grants() {
    let s = server().await;
    let writer = b("fgraph");
    let old = get_as(
        &s.app,
        "/api/v1/datasets/ppl/forms?focus=http://example.org/alice",
        Some(&writer),
    )
    .await
    .header("etag");
    let r = update_as(&s.app, "ppl", &b("fadmin"), r#"PREFIX skos: <http://www.w3.org/2004/02/skos/core#>
        INSERT DATA { <urn:c> a skos:Concept . GRAPH <urn:hidden> { <urn:c> a skos:Concept ; skos:note "secret" } }"#).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    let url = "/api/v1/datasets/ppl/forms?focus=urn:c&shapes=skos&graph=";
    let model = get_as(&s.app, &format!("{url}default"), Some(&writer)).await;
    assert_eq!(model.status, StatusCode::OK, "{}", model.text());
    assert!(!model.text().contains("secret"));
    let tag = model.header("etag");
    let id = "<http://www.w3.org/2004/02/skos/core#note>";
    let body = json!({"focus":"urn:c", "shapes":"skos", "graph":"default",
        "changes":[{"field":id,"add":[{"type":"literal","value":"visible"}]}],"expect":{id:[]}})
    .to_string();
    for op in ["check", "save"] {
        let uri = format!("/api/v1/datasets/ppl/forms/{op}");
        for (etag, change, status) in [
            (
                &old,
                name_change().to_string(),
                StatusCode::PRECONDITION_FAILED,
            ),
            (
                &tag,
                body.replace("default", "urn:hidden"),
                StatusCode::NOT_FOUND,
            ),
            (&tag, body.clone(), StatusCode::OK),
        ] {
            let r = call(
                &s.app,
                "POST",
                &uri,
                &[
                    ("authorization", &writer),
                    ("content-type", "application/json"),
                    ("if-match", etag),
                ],
                &change,
            )
            .await;
            assert_eq!(r.status, status, "{op}: {}", r.text());
            assert!(!r.text().contains("secret"));
            if status.is_success() && op == "check" {
                assert_eq!(r.json()["validation"]["withheld"], true);
            }
        }
    }
}
