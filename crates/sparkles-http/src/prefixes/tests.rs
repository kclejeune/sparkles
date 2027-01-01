use super::*;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

fn setup(config: J, frozen: bool) -> (tempfile::TempDir, Arc<AppState>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(&path, config.to_string()).unwrap();
    let mut st = AppState::new(dir.path(), Default::default(), Duration::from_secs(30)).unwrap();
    st.settings = settings::Settings::load(&path, None).unwrap();
    st.config_registry.lock_config = frozen;
    let st = Arc::new(st);
    for name in ["ds", "other"] {
        st.attach(name, DbType::Mem, None).unwrap();
    }
    let app = router(st.clone());
    (dir, st, app)
}

async fn send(app: &Router, ds: &str, operation: &str, body: Option<J>) -> (StatusCode, J) {
    let url = format!("/api/v1/datasets/{ds}/prefixes{operation}");
    let req = match body {
        Some(doc) => Request::post(url)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(doc.to_string())),
        None => Request::get(url).body(Body::empty()),
    }
    .unwrap();
    let response = app.clone().oneshot(req).await.unwrap();
    let code = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        code,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("{code} {}", String::from_utf8_lossy(&bytes))),
    )
}

#[tokio::test]
async fn discovery_only_uses_visible_stored_iris_and_preserves_settings() {
    let (_dir, st, app) = setup(
        json!({
            "defaults":{"prefixes":{"wd":"urn:default:"}},
            "datasets":{"ds":{"prefixes":{"HP":"urn:dataset:"},"locked":["prefixes.CHEBI"]}}
        }),
        false,
    );
    let ds = st.get("ds").unwrap();
    ds.store.load(&[Source::from_bytes(br#"
        <http://purl.obolibrary.org/obo/GO_123> <http://www.w3.org/ns/dcat#theme> <http://www.wikidata.org/entity/Q1> .
        <http://purl.obolibrary.org/obo/HP_3> <http://purl.obolibrary.org/obo/CHEBI_2> "http://dbpedia.org/resource/Fake" .
        <urn:x-sparkles:mem:item> <urn:p> <http://purl.obolibrary.org/obo/GONE_3> .
    "#.to_vec(), RdfFormat::NTriples, None)]).unwrap();
    let (code, answer) = send(
        &app,
        "ds",
        "?discover=true&iri=http://purl.obolibrary.org/obo/GO_123",
        None,
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{answer}");
    assert_eq!(
        answer["discovered"],
        json!({"GO":"http://purl.obolibrary.org/obo/GO_", "dcat":"http://www.w3.org/ns/dcat#"})
    );
    assert_eq!(answer["prefixes"]["wd"], "urn:default:");
    assert_eq!(answer["prefixes"]["HP"], "urn:dataset:");
    assert_eq!(answer["prefixes"]["mem"], "urn:x-sparkles:mem:");
    assert_eq!(answer["curie"], "GO:123");
    assert!(
        answer["sparql"]
            .as_str()
            .unwrap()
            .contains("PREFIX GO: <http://purl.obolibrary.org/obo/GO_>")
    );
    assert!(
        answer["turtle"]
            .as_str()
            .unwrap()
            .contains("@prefix dcat: <http://www.w3.org/ns/dcat#> .")
    );
    assert_eq!(
        send(&app, "other", "?discover=true", None).await.1["discovered"],
        json!({})
    );
    assert_eq!(send(&app, "ds", "", None).await.1["prefixes"], json!({}));

    let query = format!(
        "{}ASK {{ GO:123 dcat:theme ?o }}",
        answer["sparql"].as_str().unwrap()
    );
    assert!(ds.dataset.ask(&query).unwrap());
    let data = format!(
        "{}GO:123 dcat:theme <urn:o> .",
        answer["turtle"].as_str().unwrap()
    );
    let other = st.get("other").unwrap();
    other
        .store
        .load(&[Source::from_bytes(
            data.into_bytes(),
            RdfFormat::Turtle,
            None,
        )])
        .unwrap();
    assert!(other.dataset.ask(&query).unwrap());

    use sparkles::access::Graphs;
    let restricted = QueryOptions {
        graphs: Some(Arc::new(GraphAccess::graphs(
            Graphs::none(),
            Graphs::none(),
        ))),
        ..Default::default()
    };
    let hidden =
        discover(&st, &ds, restricted, None).unwrap_or_else(|e| panic!("{:?}", e.into_parts()));
    assert_eq!(hidden["discovered"], json!({}));
    ds.dataset.update("CLEAR DEFAULT").unwrap();
    assert_eq!(
        send(&app, "ds", "?discover=true", None).await.1["discovered"],
        json!({})
    );
}

#[tokio::test]
async fn pack_install_is_atomic_and_respects_locks_and_pins() {
    let (_dir, st, app) = setup(json!({"datasets":{"ds":{"locked":["prefixes.GO"]}}}), false);
    assert_eq!(
        send(&app, "ds", "?packs=true", None).await.1["packs"],
        json!(PACKS)
    );
    assert_eq!(
        send(&app, "ds", "?pack=obo", None).await.1["prefixes"]["GO"],
        "http://purl.obolibrary.org/obo/GO_"
    );
    let (code, answer) = send(&app, "ds", "?pack=obo", Some(json!({}))).await;
    assert_eq!(code, StatusCode::CONFLICT, "{answer}");
    assert_eq!(answer["code"], "locked-by-config");
    assert!(st.get("ds").unwrap().store.prefixes().is_empty());
    let (code, answer) = send(
        &app,
        "ds",
        "?pack=lov&target=defaults",
        Some(json!({"settings":{"version":1,"pinned":["settings"],"settings":{}}})),
    )
    .await;
    assert_eq!(code, StatusCode::CONFLICT, "{answer}");
    let (_dir, st, app) = setup(json!({}), true);
    let (code, answer) = send(&app, "ds", "?pack=lov", Some(json!({}))).await;
    assert_eq!(code, StatusCode::CONFLICT, "{answer}");
    assert!(st.get("ds").unwrap().store.prefixes().is_empty());
}

#[tokio::test]
async fn installed_pack_keeps_explicit_bindings_and_refresh_is_request_scoped() {
    let (_dir, st, app) = setup(json!({"defaults":{"prefixes":{"HP":"urn:custom:"}}}), false);
    let body = json!({"refresh":{"GO":"urn:go:","mem":"urn:other:"}});
    let (code, answer) = send(&app, "ds", "?pack=obo", Some(body)).await;
    assert_eq!(code, StatusCode::OK, "{answer}");
    let stored = st.get("ds").unwrap().store.prefixes();
    assert_eq!(stored["GO"], "urn:go:");
    assert!(!stored.contains_key("mem"));
    assert!(!stored.contains_key("HP"));
    assert_eq!(answer["prefixes"]["HP"], "urn:custom:");
    let (_, defaults) = send(
        &app,
        "ds",
        "?pack=obo&target=defaults",
        Some(json!({"settings":{}})),
    )
    .await;
    assert_eq!(
        defaults["settings"]["defaults"]["prefixes"]["GO"],
        "http://purl.obolibrary.org/obo/GO_"
    );
    assert!(st.get("other").unwrap().store.prefixes().is_empty());
}

#[test]
fn explicit_refresh_validates_bindings_and_never_changes_the_catalog() {
    for stem in ["relative", "urn:x-sparkles:mem:"] {
        let overrides = Bindings::from([("GO".into(), stem.into())]);
        assert!(import_pack("obo", Some(overrides)).is_err());
    }
    assert!(import_pack("missing", None).is_err());
    assert_eq!(
        pack("obo").unwrap()["GO"],
        "http://purl.obolibrary.org/obo/GO_"
    );
}
