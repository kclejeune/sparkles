//! Read receipts under restricted grants (spec C35 §5).

use super::*;

const DATA: &str = r#"@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
<http://ex.org/hr> { ex:alice a ex:Manager . ex:Manager rdfs:subClassOf ex:Employee . }
"#;

fn user(name: &str, access: &str) -> String {
    format!(
        "[[users]]\nname = \"{name}\"\npassword = \"{}\"\n{access}\n",
        user_pw(name)
    )
}

fn grant(graphs: &str) -> String {
    format!("[[users.grants]]\ndataset = \"ex\"\nlevel = \"read\"\ngraphs = [{graphs}]")
}

/// The receipt that `name` gets, which the native format repeats in its metadata, and the
/// `Sparkles-Inferences` header, which both formats have or lack.
async fn receipt(app: &Router, name: &str) -> (J, Option<String>) {
    let uri = "/ex/sparql?receipt=true&query=ASK%7B%3Fs%20%3Fp%20%3Fo%7D";
    let get = async |accept: &str| {
        let auth = b(name);
        let headers = [("authorization", auth.as_str()), ("accept", accept)];
        let r = call(app, "GET", uri, &headers, "").await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text());
        r
    };
    let r = get("application/sparql-results+json").await;
    let receipt: J = serde_json::from_str(&r.header("sparkles-read-receipt")).unwrap();
    assert_eq!(receipt["commit"].to_string(), r.header("sparkles-commit"));
    let native = get("application/x-sparkles+json").await;
    let body = native.json();
    assert_eq!(body["meta"]["readReceipt"], receipt, "{name}");
    let inferences = r.all("sparkles-inferences");
    assert_eq!(native.all("sparkles-inferences"), inferences, "{name}");
    if name != "rfull" {
        // no other member of the answer counts the commits either
        assert!(!body.to_string().contains("commitsSince"), "{body}");
        assert!(
            !body.to_string().contains("since materialization"),
            "{body}"
        );
    }
    (receipt, inferences.into_iter().next())
}

/// Materialize the inferences of the graph `ex:hr`.
fn materialize(ds: &sparkles_runtime::state::Dataset, profile: sparkles_reasoner::Profile) {
    let hr = || {
        vec![sparkles_reasoner::GraphRef::Named(
            "http://ex.org/hr".into(),
        )]
    };
    let request = sparkles::reasoning::ReasonRequest {
        profile,
        inputs: sparkles_reasoner::Inputs {
            data_graphs: hr(),
            ontology_graphs: hr(),
            ..Default::default()
        },
        ..Default::default()
    };
    ds.dataset.reasoning().run(&request).unwrap();
}

/// Make the materialized inferences stale.
fn change_input(ds: &sparkles_runtime::state::Dataset) {
    auth_test_support::load_rdf(
        &ds.store,
        "<http://ex.org/hr> { <http://ex.org/bob> a <http://ex.org/Manager> . }",
        oxrdfio::RdfFormat::TriG,
    );
}

#[tokio::test]
async fn a_restricted_receipt_counts_no_hidden_commits() {
    let config = [
        user("rfull", "datasets = { ex = \"read\" }"),
        user(
            "rinferred",
            &grant("\"http://ex.org/hr\", \"urn:x-sparkles:inferred\""),
        ),
        user("rhr", &grant("\"http://ex.org/hr\"")),
    ]
    .join("\n");
    let (_dir, st, app) = build_custom_auth(
        config,
        StoreOptions::default(),
        "ex",
        DATA,
        oxrdfio::RdfFormat::TriG,
    );
    let ds = st.get("ex").unwrap();
    materialize(&ds, sparkles_reasoner::Profile::Rdfs);
    change_input(&ds);

    let (full, inferences) = receipt(&app, "rfull").await;
    assert_eq!(inferences.as_deref(), Some("stale; commits-since=1"));
    assert_eq!(full["effectiveReasoning"]["freshness"], "stale");
    assert_eq!(full["effectiveReasoning"]["commitsSince"], 1);
    let (restricted, inferences) = receipt(&app, "rinferred").await;
    assert_eq!(inferences.as_deref(), Some("stale"));
    assert_eq!(restricted["evidenceSource"], "materialized");
    assert_eq!(restricted["effectiveReasoning"]["freshness"], "stale");
    assert!(
        restricted["effectiveReasoning"]
            .get("commitsSince")
            .is_none()
    );
    let (hidden, inferences) = receipt(&app, "rhr").await;
    assert_eq!(inferences, None);
    assert_eq!(hidden["evidenceSource"], "asserted");
    assert_eq!(hidden["effectiveReasoning"]["profile"], "none");
}

/// A caller who may read the inferred graph but none of its quads, each of which rests on
/// a triple that a protection hides, learns nothing of the materialization.
#[tokio::test]
async fn inferences_without_visible_support_are_no_evidence() {
    let config = [
        "[[protections]]
name = \"hierarchy\"
dataset = \"ex\"
predicates = [\"http://www.w3.org/2000/01/rdf-schema#subClassOf\"]
inferences = \"supported\"
"
        .to_string(),
        user(
            "rfull",
            "[[users.grants]]\ndataset = \"ex\"\nlevel = \"read\"\nlifts = [\"hierarchy\"]",
        ),
        user("rproof", "datasets = { ex = \"read\" }"),
    ]
    .join("\n");
    let (_dir, st, app) = build_custom_auth(
        config,
        StoreOptions::default(),
        "ex",
        DATA,
        oxrdfio::RdfFormat::TriG,
    );
    let ds = st.get("ex").unwrap();
    materialize(&ds, sparkles_reasoner::Profile::RdfsSimple);
    for stale in [false, true] {
        if stale {
            change_input(&ds);
        }
        let (full, inferences) = receipt(&app, "rfull").await;
        assert_eq!(full["evidenceSource"], "materialized");
        assert_eq!(full["effectiveReasoning"]["profile"], "rdfs-simple");
        assert_eq!(
            inferences.as_deref(),
            stale.then_some("stale; commits-since=1")
        );
        let (proof, inferences) = receipt(&app, "rproof").await;
        assert_eq!(proof["evidenceSource"], "asserted", "{proof}");
        assert_eq!(
            proof["effectiveReasoning"],
            serde_json::json!({ "profile": "none", "freshness": "notApplicable" })
        );
        assert_eq!(inferences, None);
    }
}
