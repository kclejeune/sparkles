//! How DESCRIBE describes a resource (spec G06 Phase 2): the dataset's setting at
//! `/api/v1/datasets/{ds}/settings/describe`, kept in its `describe.json`, and the request parameters that
//! choose another mode or lower the limits for one query.
//!
//! Authorization (the route table in `auth/routes.rs`): `GET` needs `read` on `{ds}`,
//! `PUT` and `DELETE` need `admin`.

use super::*;
use sparkles::sparql::describe::DescribeOptions;

pub use sparkles_runtime::http::describe_ctx::{
    SPARKLES_DESCRIBE_TRUNCATED, request_options, validate_params,
};

/// The setting as `GET /api/v1/datasets/{ds}/settings/describe` reports it.
pub fn status_json(ds: &Dataset) -> J {
    serde_json::to_value(ds.dataset.settings().describe().status()).unwrap_or_default()
}

async fn get_setting(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    let ds = dataset(&st, &name)?;
    Ok(Json(status_json(&ds)))
}

/// `PUT /api/v1/datasets/{ds}/settings/describe`: replace the setting with the JSON object's options. Options it
/// leaves out take their defaults.
async fn put_setting(
    State(st): St,
    Path(name): Path<String>,
    AdminBody(body): AdminBody,
) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    let mut j: J = serde_json::from_slice(&body)
        .map_err(|e| err(StatusCode::BAD_REQUEST, format!("invalid JSON: {e}")))?;
    // what GET reports may be sent back as it is
    if let Some(o) = j.as_object_mut() {
        o.remove("source");
        o.remove("modes");
    }
    let s =
        DescribeOptions::from_json(&j).map_err(|e| err(StatusCode::BAD_REQUEST, e.to_string()))?;
    blocking(move || {
        ds.dataset.settings().describe().set(s)?;
        tracing::info!(target: "sparkles::http::describe", "/{}: DESCRIBE setting changed", ds.name);
        Ok(Json(status_json(&ds)))
    })
    .await
}

/// `DELETE /api/v1/datasets/{ds}/settings/describe`: back to the defaults.
async fn delete_setting(State(st): St, Path(name): Path<String>) -> ApiResult<Json<J>> {
    if st.read_only {
        return Err(sparkles_runtime::config::Refusal::ServerReadOnly.into());
    }
    let ds = dataset(&st, &name)?;
    blocking(move || {
        ds.dataset.settings().describe().reset()?;
        Ok(Json(status_json(&ds)))
    })
    .await
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(
        "/api/v1/datasets/{ds}/settings/describe",
        get(get_setting).put(put_setting).delete(delete_setting),
    )
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::extract::Request;
    use axum::http::{HeaderMap, StatusCode};
    use serde_json::Value as J;
    use sparkles::store::StoreOptions;
    use sparkles_runtime::state::{AppState, DbType};
    use std::sync::Arc;
    use std::time::Duration;
    use tower::ServiceExt;

    const DATA: &str = "@prefix ex: <http://ex.org/> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
ex:a ex:p ex:b ; ex:q [ ex:r 1 ] .
ex:b rdfs:label \"B\" .
ex:z ex:link ex:a .
";

    /// The status, the headers and the body of a response.
    async fn call(app: &axum::Router, req: Request<Body>) -> (StatusCode, HeaderMap, String) {
        let res = app.clone().oneshot(req).await.unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let body = axum::body::to_bytes(res.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, headers, String::from_utf8_lossy(&body).into_owned())
    }

    fn json(body: &str) -> J {
        serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
    }

    fn put(body: &str) -> Request<Body> {
        Request::put("/api/v1/datasets/d/settings/describe")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    }

    /// `DESCRIBE ex:a` as N-Triples, with extra query parameters: its lines, sorted.
    async fn describe(app: &axum::Router, params: &str) -> (StatusCode, HeaderMap, Vec<String>) {
        let q = "DESCRIBE%20%3Chttp%3A%2F%2Fex.org%2Fa%3E";
        let req = Request::get(format!("/d/sparql?query={q}{params}"))
            .header("accept", "application/n-triples")
            .body(Body::empty())
            .unwrap();
        let (s, h, body) = call(app, req).await;
        let mut lines: Vec<String> = body
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(str::to_string)
            .collect();
        lines.sort();
        (s, h, lines)
    }

    #[tokio::test]
    async fn the_setting_and_the_request_choose_the_description() {
        let dir = tempfile::tempdir().unwrap();
        let open = || {
            Arc::new(
                AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30))
                    .unwrap(),
            )
        };
        let st = open();
        st.create("d", DbType::Persistent).unwrap();
        st.get("d")
            .unwrap()
            .store
            .load(&[sparkles::io::Source::from_bytes(
                DATA.as_bytes().to_vec(),
                sparkles::io::RdfFormat::Turtle,
                None,
            )])
            .unwrap();
        let app = crate::router(st.clone());
        let get = || {
            Request::get("/api/v1/datasets/d/settings/describe")
                .body(Body::empty())
                .unwrap()
        };
        let (s, _, body) = call(&app, get()).await;
        let j = json(&body);
        assert_eq!(s, StatusCode::OK);
        assert_eq!(
            (j["mode"].as_str(), j["source"].as_str()),
            (Some("cbd"), Some("default"))
        );
        // the default: the resource's triples and its blank node's
        let (_, _, lines) = describe(&app, "").await;
        assert_eq!(lines.len(), 3, "{lines:?}");

        let handler = r#"{"mode":"query:links"}"#;
        assert_eq!(call(&app, put(handler)).await.0, StatusCode::BAD_REQUEST);
        let definition = serde_json::from_value(serde_json::json!({
            "query":"CONSTRUCT { ?resource <urn:copy> ?v } WHERE { ?resource <http://ex.org/p> ?v }",
            "parameters":{"resource":{"type":"term"}}
        })).unwrap();
        st.get("d")
            .unwrap()
            .dataset
            .queries()
            .put("links", definition, Default::default())
            .unwrap();
        let (s, _, body) = call(&app, put(handler)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        let (_, _, lines) = describe(&app, "").await;
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("urn:copy"));
        assert_eq!(describe(&app, "&describe=cbd").await.2.len(), 3);

        // the dataset's setting
        let (s, _, body) = call(&app, put(r#"{"mode": "scbd", "labels": true}"#)).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        // a request names the handler that the setting no longer does
        let (s, _, lines) = describe(&app, "&describe=query:links").await;
        assert_eq!(s, StatusCode::OK, "{lines:?}");
        assert_eq!(lines.len(), 1, "{lines:?}");
        let (s, _, _) = describe(&app, "&describe=query:absent").await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
        let j = json(&body);
        assert_eq!(
            (j["mode"].as_str(), j["source"].as_str()),
            (Some("scbd"), Some("dataset"))
        );
        let (_, _, lines) = describe(&app, "").await;
        assert_eq!(lines.len(), 5, "{lines:?}");
        assert!(lines.iter().any(|l| l.contains("ex.org/link")), "{lines:?}");
        assert!(
            lines.iter().any(|l| l.contains("rdf-schema#label")),
            "{lines:?}"
        );
        let root = st.get("d").unwrap().store.root().unwrap().to_path_buf();
        assert!(root.join(sparkles::store::DESCRIBE_FILE).exists());
        // what GET reports can be sent back as it is
        let (s, _, _) = call(&app, put(&body)).await;
        assert_eq!(s, StatusCode::OK);

        // the service description lists it
        let req = Request::get("/d/sparql")
            .header("accept", "application/n-triples")
            .body(Body::empty())
            .unwrap();
        let (_, _, sd) = call(&app, req).await;
        assert!(
            sd.contains("<urn:x-sparkles:describeMode> \"scbd\""),
            "{sd}"
        );
        assert!(
            sd.contains("<urn:x-sparkles:describeLabels> \"true\""),
            "{sd}"
        );

        // kept across a restart
        drop(app);
        drop(st);
        let st = open();
        let app = crate::router(st.clone());
        let (_, _, lines) = describe(&app, "").await;
        assert_eq!(lines.len(), 5, "{lines:?}");

        // a request's mode and limits
        let (_, _, lines) = describe(&app, "&describe=outgoing&describe-labels=false").await;
        assert_eq!(lines.len(), 2, "{lines:?}");
        let (s, h, lines) = describe(&app, "&describe-max-triples=1").await;
        assert_eq!((s, lines.len()), (StatusCode::OK, 1));
        assert_eq!(h[super::SPARKLES_DESCRIBE_TRUNCATED], "true");
        let (_, h, _) = describe(&app, "").await;
        assert!(!h.contains_key(super::SPARKLES_DESCRIBE_TRUNCATED));
        // a streamed description answered whole says so as the eager one does
        let (s, h, lines) = describe(&app, "&describe-max-triples=1&execution=streaming").await;
        assert_eq!((s, lines.len()), (StatusCode::OK, 1));
        assert_eq!(h[super::SPARKLES_DESCRIBE_TRUNCATED], "true");
        let (_, h, _) = describe(&app, "&execution=streaming").await;
        assert!(!h.contains_key(super::SPARKLES_DESCRIBE_TRUNCATED));
        for bad in [
            "&describe=everything",
            "&describe-labels=maybe",
            "&describe-max-triples=0",
            "&describe-max-depth=x",
        ] {
            let (s, _, _) = describe(&app, bad).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
        }

        // a malformed setting, then removal
        for bad in [r#"{"mode": "all"}"#, r#"{"depth": 2}"#, "[]", "{"] {
            let (s, _, _) = call(&app, put(bad)).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}");
        }
        let req = Request::delete("/api/v1/datasets/d/settings/describe")
            .body(Body::empty())
            .unwrap();
        let (s, _, body) = call(&app, req).await;
        assert_eq!(
            (s, json(&body)["source"].as_str()),
            (StatusCode::OK, Some("default"))
        );
        assert!(!root.join(sparkles::store::DESCRIBE_FILE).exists());
        let (_, _, lines) = describe(&app, "").await;
        assert_eq!(lines.len(), 3, "{lines:?}");
    }
}
