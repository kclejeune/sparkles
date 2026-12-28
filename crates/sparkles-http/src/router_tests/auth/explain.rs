//! `POST /api/v1/datasets/{ds}/reasoning/explain` under restricted views (U10 §3.3, A9): a caller who
//! cannot read the ontology graph gets the answer of a triple that is not entailed.

use super::*;
use serde_json::json;

const DATA: &str = r#"@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
<http://ex.org/hr> { ex:alice ex:manages ex:team7 . }
<http://ex.org/ontology> { ex:Manager rdfs:subClassOf ex:Employee . ex:manages rdfs:domain ex:Manager . }
"#;

fn users() -> String {
    format!(
        r#"
[[users]]
name = "efull"
password = "{efull}"
datasets = {{ ex = "read" }}

[[users]]
name = "ehr"
password = "{ehr}"
[[users.grants]]
dataset = "ex"
level = "read"
graphs = ["http://ex.org/hr", "urn:x-sparkles:inferred"]

[[users]]
name = "eboth"
password = "{eboth}"
[[users.grants]]
dataset = "ex"
level = "read"
graphs = ["http://ex.org/hr", "http://ex.org/ontology", "urn:x-sparkles:inferred"]
"#,
        efull = user_pw("efull"),
        ehr = user_pw("ehr"),
        eboth = user_pw("eboth"),
    )
}

fn server() -> (tempfile::TempDir, Arc<AppState>, Router) {
    let (dir, st, app) = build_custom_auth(
        users(),
        StoreOptions::default(),
        "ex",
        DATA,
        oxrdfio::RdfFormat::TriG,
    );
    let ds = st.get("ex").unwrap();
    let req = sparkles::reasoning::ReasonRequest {
        inputs: sparkles_reasoner::Inputs {
            data_graphs: vec![sparkles_reasoner::GraphRef::Named(
                "http://ex.org/hr".into(),
            )],
            ontology_graphs: vec![sparkles_reasoner::GraphRef::Named(
                "http://ex.org/ontology".into(),
            )],
            ..Default::default()
        },
        ..Default::default()
    };
    ds.dataset.reasoning().run(&req).unwrap();
    (dir, st, app)
}

async fn explain(app: &Router, user: &str, s: &str, o: &str, source: &str) -> R {
    let body = json!({
        "triple": {
            "s": {"type": "uri", "value": format!("http://ex.org/{s}")},
            "p": {"type": "uri", "value": "http://www.w3.org/1999/02/22-rdf-syntax-ns#type"},
            "o": {"type": "uri", "value": format!("http://ex.org/{o}")},
        },
        "maxTrees": 5,
        "source": source,
    });
    post_json_user(
        app,
        user,
        "/api/v1/datasets/ex/reasoning/explain",
        &body.to_string(),
    )
    .await
}

#[tokio::test]
async fn a_hidden_ontology_answers_as_not_entailed() {
    let (_dir, _st, app) = server();
    for source in ["materialized", "demand"] {
        let full = explain(&app, "efull", "alice", "Employee", source).await;
        assert_eq!(full.status, StatusCode::OK, "{}", full.text());
        assert_eq!(full.json()["source"], source);
        assert_eq!(full.json()["trees"][0]["rule"]["name"], "rdfs9");
        let both = explain(&app, "eboth", "alice", "Employee", source).await;
        assert_eq!(both.status, StatusCode::OK, "{}", both.text());

        let hidden = explain(&app, "ehr", "alice", "Employee", source).await;
        let absent = explain(&app, "efull", "bob", "Employee", source).await;
        for r in [&hidden, &absent] {
            assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
            assert_eq!(r.json()["code"], "no-visible-derivation");
        }
        let strip = |r: &R| {
            let mut j = r.json();
            j.as_object_mut().unwrap().remove("requestId");
            j
        };
        assert_eq!(strip(&hidden), strip(&absent));
    }
}
