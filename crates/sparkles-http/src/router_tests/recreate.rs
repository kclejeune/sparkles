//! Deleting a persistent dataset over `DELETE /$/datasets/{ds}` frees its name for
//! `POST /$/datasets` at once, including a dataset that failed to open.

use super::*;
use serde_json::json;

fn open_state(dir: &std::path::Path) -> Arc<AppState> {
    Arc::new(AppState::new(dir, StoreOptions::default(), Duration::from_secs(30)).unwrap())
}

async fn create(app: &Router, name: &str, text: bool) -> Resp {
    let body = json!({"dbName": name, "dbType": "persistent", "text": text}).to_string();
    send(app, json_req("POST", "/$/datasets", body)).await
}

async fn delete(app: &Router, name: &str) -> Resp {
    send(app, empty_req("DELETE", &format!("/$/datasets/{name}"))).await
}

async fn count(app: &Router, name: &str) -> usize {
    let r = send(
        app,
        Request::post(format!("/{name}/sparql"))
            .header(header::CONTENT_TYPE, "application/sparql-query")
            .header(header::ACCEPT, "application/sparql-results+json")
            .body(Body::from("SELECT * { ?s ?p ?o }"))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    r.json()["results"]["bindings"].as_array().unwrap().len()
}

/// The hits of a full-text search for "fox", or `None` when the dataset has no
/// full-text index.
#[cfg(feature = "text")]
async fn fox_hits(app: &Router, name: &str) -> Option<usize> {
    let r = get_uri(app, &format!("/api/v1/datasets/{name}/search/text?q=fox")).await;
    (r.status == StatusCode::OK).then(|| r.json()["hits"].as_array().unwrap().len())
}

/// A persistent dataset deleted over HTTP is created again under its name at once,
/// with or without full-text search on either side. The new one is empty, its text
/// index has none of the old literals, and a restart opens it as it is.
#[tokio::test(flavor = "multi_thread")]
async fn deleted_dataset_is_created_again() {
    let texts: &[(bool, bool)] = if cfg!(feature = "text") {
        &[(false, false), (true, true), (true, false), (false, true)]
    } else {
        &[(false, false)]
    };
    for &(before, after) in texts {
        let dir = tempfile::tempdir().unwrap();
        let name = "re";
        {
            let st = open_state(dir.path());
            let app = router(st.clone());
            let r = create(&app, name, before).await;
            assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
            let r = send(
                &app,
                Request::post(format!("/{name}/update"))
                    .header(header::CONTENT_TYPE, "application/sparql-update")
                    .body(Body::from(
                        "INSERT DATA { <urn:old> <http://www.w3.org/2000/01/rdf-schema#label> \"fox\" }",
                    ))
                    .unwrap(),
            )
            .await;
            assert!(r.status.is_success(), "{}", r.text());
            #[cfg(feature = "text")]
            assert_eq!(fox_hits(&app, name).await, before.then_some(1));

            let r = delete(&app, name).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text());
            let r = create(&app, name, after).await;
            assert_eq!(
                r.status,
                StatusCode::CREATED,
                "{before} {after}: {}",
                r.text()
            );
            assert_eq!(count(&app, name).await, 0);
            #[cfg(feature = "text")]
            assert_eq!(fox_hits(&app, name).await, after.then_some(0));
            drop(app);
            drop(st);
        }
        let st = open_state(dir.path());
        let app = router(st.clone());
        assert!(st.catalog.refused().is_empty());
        assert_eq!(count(&app, name).await, 0);
        #[cfg(feature = "text")]
        assert_eq!(fox_hits(&app, name).await, after.then_some(0));
    }
}

/// A persistent dataset that a restart leaves closed because it does not open is
/// deleted over HTTP once startup is over, and its name is created again. Before the
/// fix, the delete answered 503 and the create 409 "registered but closed", whatever
/// the restarts.
#[tokio::test(flavor = "multi_thread")]
async fn refused_dataset_is_deleted_and_created_again() {
    let dir = tempfile::tempdir().unwrap();
    let st = open_state(dir.path());
    let app = router(st.clone());
    let r = create(&app, "broken", false).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let root = st
        .get("broken")
        .unwrap()
        .store
        .root()
        .unwrap()
        .to_path_buf();
    drop(app);
    drop(st);
    std::fs::remove_file(root.join("CURRENT")).unwrap();

    let st = open_state(dir.path());
    let app = router(st.clone());
    assert_eq!(st.catalog.refusal("broken").unwrap().kind, "missing");
    let r = create(&app, "broken", false).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text());
    assert_eq!(r.json()["code"], "dataset-closed", "{}", r.text());
    assert!(!r.text().contains("databases/"), "{}", r.text());

    // startup steps still to run may name it, so it is deleted only once they have,
    // and not by a server that drains before its startup finished
    let r = delete(&app, "broken").await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(r.json()["code"], "dataset-failed");
    st.set_phase(sparkles_runtime::obs::Phase::Draining);
    let r = delete(&app, "broken").await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(r.json()["code"], "dataset-failed");
    assert!(st.catalog.refusal("broken").is_some());
    st.set_phase(sparkles_runtime::obs::Phase::Ready);
    let r = delete(&app, "broken").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert!(st.catalog.refusal("broken").is_none());
    assert!(!root.exists());
    let r = delete(&app, "broken").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.text());
    let r = create(&app, "broken", false).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    assert_eq!(count(&app, "broken").await, 0);
    drop(app);
    drop(st);

    let st = open_state(dir.path());
    assert!(st.catalog.refused().is_empty());
    assert_eq!(count(&router(st.clone()), "broken").await, 0);
}

/// The server's delete of a refused dataset reports the identity that the catalog's
/// delete removed, which the audit record carries, although the dataset is not open.
#[tokio::test(flavor = "multi_thread")]
async fn refused_dataset_delete_reports_its_identity() {
    let dir = tempfile::tempdir().unwrap();
    let st = open_state(dir.path());
    let app = router(st.clone());
    let r = create(&app, "broken", false).await;
    assert_eq!(r.status, StatusCode::CREATED, "{}", r.text());
    let ds = st.get("broken").unwrap();
    let (id, root) = (
        ds.store.dataset_id(),
        ds.store.root().unwrap().to_path_buf(),
    );
    drop(ds);
    drop(app);
    drop(st);
    std::fs::remove_file(root.join("CURRENT")).unwrap();

    let st = open_state(dir.path());
    assert!(st.catalog.refusal("broken").is_some());
    assert!(st.catalog.info("broken").is_none());
    assert_eq!(
        st.delete_with_audit_identity("broken").unwrap(),
        (true, Some(id))
    );
    assert_eq!(
        st.delete_with_audit_identity("broken").unwrap(),
        (false, None)
    );
}
