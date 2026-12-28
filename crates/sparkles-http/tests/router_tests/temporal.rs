use super::*;
use serde_json::json;
use sparkles_runtime::auth::Principal;
use sparkles_runtime::http::{caller::CallerContext, params::Params};
use sparkles_runtime::settings::{store_runtime, temporal::TEMPORAL};

async fn select(app: &Router, payload: &J) -> Resp {
    send(
        app,
        Request::post("/api/v1/datasets/ds/temporal/select")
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
    let query = "SELECT ?claim ?n WHERE { VALUES (?claim ?n) { (<urn:c> 1) (<urn:hidden> 2) (42 3) (<urn:conflict> 4) } FILTER(?n <= ?ceiling && ?n != ?excluded) } ORDER BY ?n";
    let def = serde_json::from_value(json!({"query":query, "parameters":{
        "ceiling":{"type":"integer","default":4},
        "excluded":{"type":"integer","list":true}
    }}))
    .unwrap();
    let saved = ds
        .dataset
        .queries()
        .put("candidate", def, Default::default())
        .unwrap();
    let candidate = json!({"name":"candidate","version":1,"digest":saved.stored.version.digest});
    let data = r#"@prefix vt: <urn:x-sparkles:valid-time:> .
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
        GRAPH <urn:sources> {
            <urn:rev> a ev:SourceRevision ; ev:availabilityReceipt <urn:op> ;
                ev:firstAvailableAt "2024-03-01T00:00:00Z"^^xsd:dateTime .
            <urn:op> a ev:Operation ; ev:datasetId "DATASET" ; ev:branchId "BRANCH" ; ev:commit 2 ;
                prov:endedAtTime "2024-03-01T00:00:00Z"^^xsd:dateTime .
        }
        GRAPH <urn:private> {
            <urn:hidden> a ev:Claim ; prov:wasDerivedFrom <urn:secret> ; vt:validDuring <urn:secret-date> .
        }"#.replace("DATASET", &ds.store.owner_dataset_id().to_string()).replace("BRANCH", &ds.store.branch_id().to_string());
    ds.store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            oxrdfio::RdfFormat::TriG,
            None,
        )])
        .unwrap();
    let head = ds.store.head_commit().seq;
    let mut request = json!({"datasetId":ds.store.owner_dataset_id(),"branchId":ds.store.branch_id(),
        "at":"head","candidate":candidate,"profile":1,"validAt":"2024-01-01T00:00:00Z",
        "parameters":{"excluded":[5]}});
    assert_eq!(select(&app, &request).await.status, StatusCode::NOT_FOUND);
    store_runtime(
        &state,
        &ds,
        &TEMPORAL,
        &json!({"enabled":true,"profileDigests":["sha256:32d4d68c0d7938883cb2d03eab0957940ee678fa8baa3c88d6f9f98f781fa0e8"],
        "candidates":[candidate],"claimGraphs":["urn:g","urn:sources"],"maxSpanMs":86400000}),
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
    assert_eq!(
        rows[0]["validTime"],
        json!({"kind":"at","instant_ms":1704067200000_i64})
    );
    assert_eq!(rows[0]["candidateDigest"], candidate["digest"]);
    assert_eq!(rows[1]["temporalVerdict"], "definite");
    assert_eq!(rows[1]["sourceRevision"], "urn:rev");
    assert_eq!(rows[1]["bindings"]["claim"], "<urn:c>");
    assert_eq!(rows[2]["temporalVerdict"], "unknown");
    assert!(rows[2]["reason"].is_null());
    assert!(!result.text().contains("secret"));
    assert_eq!(rows[3]["reason"], "claim-not-iri");
    assert_eq!(rows[4]["reason"], "conflicting-metadata");
    request["parameters"]["excluded"] = json!([1]);
    let filtered = select(&app, &request).await;
    assert_eq!(filtered.status, StatusCode::OK, "{}", filtered.text());
    assert_eq!(filtered.text().lines().count(), 4);
    assert!(!filtered.text().contains("<urn:c>"));
    request["parameters"]["excluded"] = json!([5]);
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
    let (visible, resolved, _) = sparkles::access::prepare_bounded_view(
        &ds.store,
        &ds.store,
        &At::Head,
        Arc::new(policy.clone()),
        &prep,
    )
    .unwrap();
    let project = |mut budget| {
        visible.project_validity(
            &ds.store,
            &resolved,
            Some(&claim),
            &graphs,
            &at,
            &mut budget,
        )
    };
    let missing = project(3).unwrap();
    assert_eq!(missing.verdict, TemporalVerdict::Unknown);
    assert!(missing.reason.is_none() && missing.revision.is_none() && missing.interval.is_none());
    assert!(project(1).is_err());
    policy.read = Graphs::none();
    let (hidden, resolved, _) = sparkles::access::prepare_bounded_view(
        &ds.store,
        &ds.store,
        &At::Head,
        Arc::new(policy),
        &prep,
    )
    .unwrap();
    let result = hidden
        .project_validity(&ds.store, &resolved, Some(&claim), &graphs, &at, &mut 0)
        .unwrap();
    assert_eq!(result.verdict, TemporalVerdict::Unknown);
    assert!(result.reason.is_none() && result.revision.is_none() && result.interval.is_none());
    control.cancel.cancel();
    assert!(matches!(project(3), Err(sparkles::Error::Cancelled)));
}

#[tokio::test]
async fn temporal_select_forbids_cache_removal_even_for_admin() {
    let Server { state, app, _dir } = server();
    let ds = state.get("ds").unwrap();
    let query = "SELECT ?claim (<http://jena.apache.org/service-enhancer#cacheRm>() AS ?removed) WHERE { VALUES ?claim { <urn:c> } }";
    let def = serde_json::from_value(json!({"query":query})).unwrap();
    let saved = ds
        .dataset
        .queries()
        .put("remove", def, Default::default())
        .unwrap();
    let candidate = json!({"name":"remove","version":1,"digest":saved.stored.version.digest});
    store_runtime(
        &state, &ds, &TEMPORAL,
        &json!({"enabled":true,"profileDigests":["sha256:32d4d68c0d7938883cb2d03eab0957940ee678fa8baa3c88d6f9f98f781fa0e8"],
        "candidates":[candidate],"claimGraphs":["urn:g"],"maxSpanMs":86400000}),
    ).unwrap();
    let body = json!({"datasetId":ds.store.owner_dataset_id(),"branchId":ds.store.branch_id(),
        "at":"head","candidate":candidate,"profile":1,"validAt":"2024-01-01T00:00:00Z"});
    sparkles_runtime::auth::set_service_cache_mgmt(true);
    let admin = Principal::local();
    let opts = CallerContext::for_caller(&state, &ds, &admin)
        .options(&Params::default(), sparkles_runtime::auth::Endpoint::Query);
    let response = select(&app, &body).await;
    sparkles_runtime::auth::set_service_cache_mgmt(false);
    assert!(opts.service_cache_mgmt);
    assert_eq!(
        response.status,
        StatusCode::FORBIDDEN,
        "{}",
        response.text()
    );
    assert!(response.text().contains("cacheRm"));
}

#[tokio::test]
async fn temporal_select_checks_min_commit_before_running_the_candidate() {
    let Server { app, _dir, .. } = server();
    let response = send(
        &app,
        Request::post("/api/v1/datasets/ds/temporal/select?minCommit=invalid")
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(response.status, StatusCode::BAD_REQUEST);
    assert!(response.text().contains("minCommit"), "{}", response.text());
}
