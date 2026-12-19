use super::*;
use serde_json::json;
use sparkles_runtime::settings::{store_runtime, temporal::TEMPORAL};

async fn select(app: &Router, payload: &J) -> Resp {
    send(
        app,
        Request::post("/ds/temporal/select")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(payload.to_string()))
            .unwrap(),
    )
    .await
}

#[tokio::test]
async fn temporal_select_pins_identity_and_streams_only_visible_validity() {
    let Server { state, app, _dir } = server();
    let ds = state.get("ds").unwrap();
    let query = "SELECT ?claim ?n WHERE { VALUES (?claim ?n) { (<urn:c> 1) (<urn:hidden> 2) (42 3) (<urn:conflict> 4) } } ORDER BY ?n";
    let def = serde_json::from_value(json!({"query":query})).unwrap();
    let saved = ds
        .dataset
        .queries()
        .put("candidate", def, Default::default())
        .unwrap();
    let candidate = json!({"name":"candidate","version":1,"digest":saved.stored.version.digest});
    let data = br#"@prefix vt: <urn:x-sparkles:valid-time:> .
        @prefix ev: <urn:x-sparkles:evidence:> .
        @prefix prov: <http://www.w3.org/ns/prov#> .
        @prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
        GRAPH <urn:g> {
            <urn:c> a ev:Claim ; prov:wasDerivedFrom <urn:rev> ; vt:validDuring <urn:i> .
            <urn:conflict> a ev:Claim ; prov:wasDerivedFrom <urn:rev> ; vt:validDuring <urn:i>, <urn:another> .
            <urn:i> vt:start <urn:s> ; vt:end <urn:e> ; vt:normalization <urn:n> .
            <urn:s> vt:kind vt:Known ; vt:precision vt:Day ;
                vt:earliest "2024-01-01T00:00:00Z"^^xsd:dateTime ; vt:latest "2024-01-01T00:00:00Z"^^xsd:dateTime .
            <urn:e> vt:kind vt:Known ; vt:precision vt:Day ;
                vt:earliest "2024-01-02T00:00:00Z"^^xsd:dateTime ; vt:latest "2024-01-02T00:00:00Z"^^xsd:dateTime .
            <urn:n> vt:status vt:Normalized ; vt:calendar vt:Gregorian ; vt:method <urn:m> ; vt:methodVersion "1" .
        }
        GRAPH <urn:private> {
            <urn:hidden> a ev:Claim ; prov:wasDerivedFrom <urn:secret> ; vt:validDuring <urn:secret-date> .
        }"#;
    ds.store
        .load(&[Source::from_bytes(
            data.to_vec(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let head = ds.store.head_commit().seq;
    let mut request = json!({"datasetId":ds.store.owner_dataset_id(),"branchId":ds.store.branch_id(),
        "at":"head","candidate":candidate,"profile":1,"validAt":"2024-01-01T00:00:00Z"});
    assert_eq!(select(&app, &request).await.status, StatusCode::NOT_FOUND);
    store_runtime(
        &state,
        &ds,
        &TEMPORAL,
        &json!({"enabled":true,"profileDigests":["sha256:32d4d68c0d7938883cb2d03eab0957940ee678fa8baa3c88d6f9f98f781fa0e8"],
        "candidates":[candidate],"claimGraphs":["urn:g"],"maxSpanMs":86400000}),
    )
    .unwrap();
    let result = select(&app, &request).await;
    assert_eq!(result.status, StatusCode::OK, "{}", result.text());
    let rows: Vec<J> = result
        .text()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(rows.len(), 5, "{rows:?}");
    assert_eq!(rows[0]["commit"], head);
    assert_eq!(rows[0]["candidateDigest"], candidate["digest"]);
    assert_eq!(rows[1]["temporalVerdict"], "definite");
    assert_eq!(rows[1]["sourceRevision"], "urn:rev");
    assert_eq!(rows[1]["bindings"]["claim"], "<urn:c>");
    assert_eq!(rows[2]["temporalVerdict"], "unknown");
    assert!(rows[2]["reason"].is_null());
    assert!(!result.text().contains("secret"));
    assert_eq!(rows[3]["reason"], "claim-not-iri");
    assert_eq!(rows[4]["reason"], "conflicting-metadata");
    request["validAt"] = json!("2024-01-02T00:00:00Z");
    assert!(select(&app, &request).await.text().contains("\"outside\""));
    request["branchId"] = json!(uuid::Uuid::nil());
    assert_eq!(select(&app, &request).await.status, StatusCode::GONE);
    request["candidate"]["name"] = json!("missing");
    request["validAt"] = J::Null;
    request["validBetween"] = json!(["2024-01-01T00:00:00Z", "2024-01-03T00:00:00Z"]);
    let bad = select(&app, &request).await;
    assert_eq!(bad.status, StatusCode::BAD_REQUEST);
    assert!(bad.text().contains("temporal-selector-invalid"));
    assert_eq!(ds.store.head_commit().seq, head);
}

#[test]
fn temporal_metadata_honors_revocation_cancellation_and_scan_limit() {
    use sparkles::access::{
        GraphAccess, Graphs, Preparation,
        contract::{TemporalVerdict, ValidTimeSelection},
    };
    use sparkles::history::At;
    use sparkles::task::Control;
    let Server { state, _dir, .. } = server();
    let ds = state.get("ds").unwrap();
    ds.dataset
        .update(
            "INSERT DATA { GRAPH <urn:g> { <urn:c> a <urn:x-sparkles:evidence:Claim> ;
        <http://www.w3.org/ns/prov#wasDerivedFrom> <urn:private> } }",
        )
        .unwrap();
    let claim = oxrdf::Term::NamedNode(oxrdf::NamedNode::new("urn:c").unwrap());
    let graphs = ["urn:g".to_string()];
    let at = ValidTimeSelection::At { instant_ms: 0 };
    let control = Control::none();
    let prep = Preparation::new(control.clone(), 16 << 20).unwrap();
    let mut policy = GraphAccess::all();
    let visible = ds
        .store
        .prepare_read_at(&At::Head, Arc::new(policy.clone()), &prep)
        .unwrap();
    let project = |mut budget| visible.project_validity(Some(&claim), &graphs, &at, &mut budget);
    assert_eq!(
        project(3).unwrap().revision.unwrap().as_str(),
        "urn:private"
    );
    assert!(project(1).is_err());
    policy.read = Graphs::none();
    let hidden = ds
        .store
        .prepare_read_at(&At::Head, Arc::new(policy), &prep)
        .unwrap();
    let result = hidden
        .project_validity(Some(&claim), &graphs, &at, &mut 0)
        .unwrap();
    assert_eq!(result.verdict, TemporalVerdict::Unknown);
    assert!(result.reason.is_none() && result.revision.is_none() && result.interval.is_none());
    control.cancel.cancel();
    assert!(matches!(project(3), Err(sparkles::Error::Cancelled)));
}
