use super::*;
use axum::{body::Body, http::Request};
use tower::ServiceExt;

fn setup(config: J, frozen: bool) -> (tempfile::TempDir, Arc<AppState>, Router) {
    setup_with(config, None, |st| st.config_registry.lock_config = frozen)
}

fn setup_with(
    config: J,
    pool: Option<u64>,
    adjust: impl FnOnce(&mut AppState),
) -> (tempfile::TempDir, Arc<AppState>, Router) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("settings.json");
    std::fs::write(&path, config.to_string()).unwrap();
    let timeout = Duration::from_secs(30);
    let mut st = AppState::with_memory(dir.path(), Default::default(), timeout, pool).unwrap();
    st.settings = settings::Settings::load(&path, None).unwrap();
    adjust(&mut st);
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

const GO_DATA: &[u8] = br#"
    <http://purl.obolibrary.org/obo/GO_1> <urn:p> <http://purl.obolibrary.org/obo/HP_1> .
"#;

fn load(st: &AppState, ds: &str) {
    let source = Source::from_bytes(GO_DATA.to_vec(), RdfFormat::NTriples, None);
    st.get(ds).unwrap().store.load(&[source]).unwrap();
}

#[tokio::test]
async fn discovery_waits_for_query_memory_and_plain_lookups_do_not() {
    const MB: u64 = 1 << 20;
    let (_dir, st, app) = setup_with(json!({}), Some(64 * MB), |st| {
        st.admission.wait = Duration::from_millis(100);
    });
    load(&st, "ds");
    let pool = st.catalog.pool().unwrap();
    // 8 MiB are left, and a query starts with 16 MiB
    let held = pool.try_grant(56 * MB).unwrap();
    let (code, answer) = send(&app, "ds", "?discover=true", None).await;
    assert_eq!(code, StatusCode::SERVICE_UNAVAILABLE, "{answer}");
    assert_eq!(answer["budget"], "server-memory");
    assert_eq!(pool.stats().rejected, 1);
    let admitted = pool.stats().admitted;
    for operation in ["", "?packs=true", "?pack=obo"] {
        let (code, answer) = send(&app, "ds", operation, None).await;
        assert_eq!(code, StatusCode::OK, "{operation}: {answer}");
    }
    assert_eq!(pool.stats().admitted, admitted);
    drop(held);
    let (code, answer) = send(&app, "ds", "?discover=true", None).await;
    assert_eq!(code, StatusCode::OK, "{answer}");
    assert!(answer["discovered"]["GO"].is_string());
    assert_eq!(pool.stats().admitted, admitted + 1);
    assert_eq!(pool.granted(), 0);
}

#[tokio::test]
async fn discovery_obeys_the_memory_budget_of_a_query() {
    let (_dir, st, app) = setup_with(json!({}), None, |st| {
        st.limits.query_memory_bytes = Some(1);
    });
    load(&st, "ds");
    let (code, answer) = send(&app, "ds", "?discover=true", None).await;
    assert_ne!(code, StatusCode::OK, "{answer}");
    assert_eq!(answer["budget"], "memory", "{code} {answer}");
    let (code, _) = send(&app, "ds", "", None).await;
    assert_eq!(code, StatusCode::OK);
}

#[tokio::test]
async fn a_declared_removal_survives_discovery_and_import() {
    let removed = json!({"prefixes":{"GO":null}});
    for config in [
        // over a binding of the defaults, on its own, and in the defaults
        json!({"defaults":{"prefixes":{"GO":"urn:go:"}}, "datasets":{"ds":removed}}),
        json!({"datasets":{"ds":removed}}),
        json!({"defaults":removed}),
    ] {
        let (_dir, st, app) = setup(config.clone(), false);
        load(&st, "ds");
        let (code, answer) = send(&app, "ds", "?discover=true", None).await;
        assert_eq!(code, StatusCode::OK, "{answer}");
        assert!(answer["discovered"]["HP"].is_string(), "{answer}");
        for map in ["discovered", "prefixes"] {
            assert!(answer[map].get("GO").is_none(), "{config}: {answer}");
        }
        let (code, answer) = send(&app, "ds", "?pack=obo", Some(json!({}))).await;
        assert_eq!(code, StatusCode::OK, "{answer}");
        assert!(answer["prefixes"]["HP"].is_string());
        assert!(answer["prefixes"].get("GO").is_none(), "{config}: {answer}");
        let stored = st.get("ds").unwrap().store.prefixes();
        assert!(stored.contains_key("HP") && !stored.contains_key("GO"));
    }
}

#[tokio::test]
async fn defaults_import_keeps_removals_of_the_server_and_the_document() {
    let removed = json!({"defaults":{"prefixes":{"GO":null}}});
    for (server, document) in [(removed.clone(), json!({})), (json!({}), removed)] {
        let (_dir, _st, app) = setup(server, false);
        let body = json!({"settings":document});
        let (code, answer) = send(&app, "ds", "?pack=obo&target=defaults", Some(body)).await;
        assert_eq!(code, StatusCode::OK, "{answer}");
        let prefixes = &answer["settings"]["defaults"]["prefixes"];
        assert!(prefixes["HP"].is_string());
        assert!(!prefixes["GO"].is_string(), "{answer}");
    }
    // the runtime removal of a dataset is a removal too
    let (_dir, st, app) = setup(json!({}), false);
    load(&st, "ds");
    let store = &st.get("ds").unwrap().store;
    store
        .set_prefix_layer(Default::default(), ["GO".to_owned()].into())
        .unwrap();
    let (_, answer) = send(&app, "ds", "?discover=true", None).await;
    assert!(answer["discovered"].get("GO").is_none(), "{answer}");
    let (code, answer) = send(&app, "ds", "?pack=obo", Some(json!({}))).await;
    assert_eq!(code, StatusCode::OK, "{answer}");
    assert!(answer["prefixes"].get("GO").is_none(), "{answer}");
}

#[tokio::test]
async fn dataset_import_refuses_a_locked_removal() {
    let lock = json!(["prefixes.GO"]);
    for (config, runtime) in [
        // the removal is in the runtime layer, in the dataset's entry or in the defaults
        (json!({"datasets":{"ds":{"locked":lock}}}), true),
        (json!({"defaults":{"locked":lock}}), true),
        (json!({"datasets":{"ds":{"locked":["prefixes"]}}}), true),
        (
            json!({"datasets":{"ds":{"prefixes":{"GO":null},"locked":lock}}}),
            false,
        ),
        (
            json!({"defaults":{"prefixes":{"GO":null}}, "datasets":{"ds":{"locked":lock}}}),
            true,
        ),
    ] {
        let (_dir, st, app) = setup(config.clone(), false);
        let store = &st.get("ds").unwrap().store;
        if runtime {
            store
                .set_prefix_layer(Default::default(), ["GO".to_owned()].into())
                .unwrap();
        }
        let (code, answer) = send(&app, "ds", "?pack=obo", Some(json!({}))).await;
        assert_eq!(code, StatusCode::CONFLICT, "{config}: {answer}");
        assert_eq!(answer["code"], "locked-by-config", "{config}");
        assert!(store.prefixes().is_empty(), "{config}");
        assert_eq!(store.removed_prefixes().contains("GO"), runtime, "{config}");
    }
    // a locked binding is kept, also over a runtime removal that the lock overrides
    let config = json!({"datasets":{"ds":{"prefixes":{"GO":"urn:go:"},"locked":lock}}});
    let (_dir, st, app) = setup(config, false);
    st.get("ds")
        .unwrap()
        .store
        .set_prefix_layer(Default::default(), ["GO".to_owned()].into())
        .unwrap();
    let (code, answer) = send(&app, "ds", "?pack=obo", Some(json!({}))).await;
    assert_eq!(code, StatusCode::OK, "{answer}");
    assert_eq!(answer["prefixes"]["GO"], "urn:go:");
    assert!(answer["prefixes"]["HP"].is_string());
}

#[tokio::test]
async fn dataset_import_refuses_a_locked_removal_under_an_equal_runtime_binding() {
    let bound = Bindings::from([("GO".to_owned(), pack("obo").unwrap()["GO"].clone())]);
    let lock = json!(["prefixes.GO"]);
    for config in [
        json!({"datasets":{"ds":{"prefixes":{"GO":null},"locked":lock}}}),
        json!({"defaults":{"prefixes":{"GO":null},"locked":lock}}),
        json!({"datasets":{"ds":{"prefixes":{"GO":null},"locked":["prefixes"]}}}),
        json!({"datasets":{"ds":{"locked":lock}}}),
    ] {
        let (_dir, st, app) = setup(config.clone(), false);
        let ds = st.get("ds").unwrap();
        // the pack restates this value, so the write itself changes no locked field
        ds.store
            .set_prefix_layer(bound.clone(), Default::default())
            .unwrap();
        let etag = settings::resolved(&st, &ds, &PREFIXES).etag;
        // a stale tag is reported before the lock
        for (tag, status, error) in [
            (None, StatusCode::CONFLICT, "locked-by-config"),
            (Some(&*etag), StatusCode::CONFLICT, "locked-by-config"),
            (
                Some("\"stale\""),
                StatusCode::PRECONDITION_FAILED,
                "precondition-failed",
            ),
        ] {
            let mut req = Request::post("/api/v1/datasets/ds/prefixes?pack=obo")
                .header(header::CONTENT_TYPE, "application/json");
            if let Some(tag) = tag {
                req = req.header(header::IF_MATCH, tag);
            }
            let req = req.body(Body::from("{}")).unwrap();
            let response = app.clone().oneshot(req).await.unwrap();
            let code = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let answer: J = serde_json::from_slice(&bytes).unwrap();
            let case = format!("{config} {tag:?}: {answer}");
            assert_eq!(code, status, "{case}");
            assert_eq!(answer["code"], error, "{case}");
            // no other entry of the pack is installed
            assert_eq!(ds.store.prefixes(), bound, "{case}");
            assert!(ds.store.removed_prefixes().is_empty(), "{case}");
        }
    }
}

#[tokio::test]
async fn defaults_import_refuses_a_locked_removal() {
    let lock = json!(["prefixes.GO"]);
    let gone = json!({"GO":null});
    let removed = json!({"defaults":{"prefixes":gone}});
    let locked = [
        json!({"defaults":{"prefixes":gone,"locked":lock}}),
        json!({"defaults":{"prefixes":gone}, "datasets":{"ds":{"locked":lock}}}),
        json!({"defaults":{"prefixes":{"GO":"urn:go:"}}, "datasets":{"ds":{"prefixes":gone,"locked":lock}}}),
    ];
    for config in &locked {
        for (server, document) in [
            (config.clone(), json!({})),
            (json!({}), config.clone()),
            // the server's own removal does not hide the lock of the document
            (removed.clone(), config.clone()),
            // nor does a limit of the document, whose prefixes are checked apart
            (
                json!({}),
                json!({"version":1,"server":{"maxPrefixes":5000},"settings":config}),
            ),
        ] {
            let (_dir, _st, app) = setup(server.clone(), false);
            let body = json!({"settings":document});
            let (code, answer) = send(&app, "ds", "?pack=obo&target=defaults", Some(body)).await;
            let case = format!("{server} {document}: {answer}");
            assert_eq!(code, StatusCode::CONFLICT, "{case}");
            assert_eq!(answer["code"], "locked-by-config", "{case}");
        }
    }
    // a locked binding of the defaults is kept, with and without a limit
    let bound = json!({"defaults":{"prefixes":{"GO":"urn:go:"},"locked":lock}});
    let entries = pack("obo").unwrap();
    for limit in [json!(null), json!(5000)] {
        let doc = json!({"version":1,"server":{"maxPrefixes":limit},"settings":bound});
        let out = import_defaults(doc, &entries).unwrap();
        let prefixes = &out["settings"]["defaults"]["prefixes"];
        assert_eq!(prefixes["GO"], "urn:go:");
        assert!(prefixes["HP"].is_string());
    }
}

#[test]
fn a_deployment_with_a_settings_file_gets_no_inline_settings() {
    let entries = pack("obo").unwrap();
    for settings in [json!(null), json!({})] {
        let doc = json!({"version":1,"server":{"settings":"settings.json"},"settings":settings});
        let e = import_defaults(doc, &entries).unwrap_err();
        assert!(e.contains("server.settings"), "{e}");
    }
    let doc = json!({"version":1,"server":{"settings":null,"data":"db"}});
    let out = import_defaults(doc, &entries).unwrap();
    assert_eq!(out["settings"]["defaults"]["prefixes"], json!(entries));
    assert_eq!(out["server"], json!({"settings":null,"data":"db"}));
}

#[test]
fn a_deployment_limit_replaces_the_limit_of_this_process() {
    let entries = pack("obo").unwrap();
    let n = entries.len();
    let import = |limit: J, settings: J| {
        let doc = json!({"version":1,"server":{"maxPrefixes":limit},"settings":settings});
        import_defaults(doc, &entries)
    };
    assert!(import(json!(n), json!({})).is_ok());
    let e = import(json!(n - 1), json!({})).unwrap_err();
    assert!(e.contains("server.maxPrefixes"), "{e}");
    // the limit holds for what each dataset ends up with
    let own = json!({"datasets":{"ds":{"prefixes":{"ex":"urn:ex:"}}}});
    let e = import(json!(n), own.clone()).unwrap_err();
    assert!(e.contains("datasets.ds"), "{e}");
    assert!(import(json!(n + 1), own).is_ok());
    // a removal makes room, and a well-known binding takes none
    let gone = json!({"datasets":{"ds":{"prefixes":{"ex":"urn:ex:","GO":null}}}});
    assert!(import(json!(n), gone).is_ok());
    // a limit above that of this process, or none, is honored as well
    let many: Bindings = (0..sparkles::store::DEFAULT_MAX_PREFIXES)
        .map(|i| (format!("p{i}"), format!("urn:p{i}:")))
        .collect();
    let many = json!({"defaults":{"prefixes":many}});
    assert!(import(json!(null), many.clone()).is_err());
    assert!(import(json!(5000), many.clone()).is_ok());
    let out = import(json!(0), many).unwrap();
    assert_eq!(out["settings"]["defaults"]["prefixes"]["p7"], "urn:p7:");
    for bad in [json!("12"), json!(-1)] {
        assert!(import(bad, json!({})).is_err());
    }
    // the other checks still hold under a limit of the document
    for bad in [
        json!({"defaults":{"prefixes":{"ex":"relative"}}}),
        json!({"defaults":{"prefixes":{"ex":1}}}),
        json!({"defaults":{"prefixes":[]}}),
        json!({"defaults":{"unknown":{}}}),
        json!({"datasets":{"ds":{"locked":["prefixes.GO"]}}}),
    ] {
        assert!(import(json!(5000), bad.clone()).is_err(), "{bad}");
    }
}

#[test]
fn the_description_names_the_bundled_packs() {
    let doc = sparkles_runtime::openapi::build("test");
    let route = &doc["paths"]["/api/v1/datasets/{ds}/prefixes"];
    for method in ["get", "post"] {
        let pack = route[method]["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["name"] == "pack")
            .unwrap();
        assert_eq!(pack["schema"]["enum"], json!(PACKS), "{method}");
    }
}
