use axum::{
    Json, Router,
    extract::Request,
    http::StatusCode,
    routing::{get, post},
};
use serde_json::{Value, json};
use sparkles_client::{
    Client,
    catalog::{HarvestRequest, Recipe, Search},
};
use tokio::net::TcpListener;

#[tokio::test]
async fn catalog_queries_and_task_observations() -> sparkles_client::Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/prefix", listener.local_addr().unwrap());
    let task = |state: &str| json!({"id":"42","kind":"source-fetch","dataset":"","state":state,"cancellable":false,"startedAt":"now"});
    let queued = task("queued");
    let mut failed = task("failed");
    failed["detail"] = json!({"error":{"status":409,"error":"retired","code":"version-retired"}});
    let mut done = task("done");
    done["detail"] = json!({"result":{"resource":"go","version":"1+2","files":[]},"progress":{"phase":"verifying","resource":"go","version":"1+2","source":1,"sources":1,"receivedBytes":17,"totalBytes":17,"reused":false}});
    let app = Router::new()
        .route(
            "/prefix/api/v1/datasets/books/catalog/load",
            post(move |Json(body): Json<Value>| async move {
                assert_eq!(body["inputs"][0]["source"]["version"], "old");
                (StatusCode::ACCEPTED, Json(failed))
            }),
        )
        .route(
            "/prefix/api/v1/server/catalog/resources",
            get(|r: Request| async move {
                assert_eq!(
                    r.uri().query(),
                    Some("q=Gene+%26+cell&registry=obo&license=cc&limit=2&offset=1")
                );
                Json(json!({"resources":[],"access":{"admin":false,"create":[]}}))
            }),
        )
        .route(
            "/prefix/api/v1/server/catalog/sources/harvest",
            post(|Json(body): Json<Value>| async move {
                assert_eq!(body, json!({"registry":"obo","query":"gene"}));
                Json(json!({"candidates":[],"inputs":[]}))
            }),
        )
        .route(
            "/prefix/api/v1/server/catalog/resources/go/versions/{version}/fetch",
            post(move |r: Request| async move {
                assert_eq!(r.uri().query(), Some("async=true"));
                (StatusCode::ACCEPTED, Json(queued))
            }),
        )
        .route(
            "/prefix/api/v1/server/tasks/42",
            get(move || async move { Json(done) }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = Client::new(&url)?;
    let api = client.catalog();
    let list = api
        .search_resources(&Search {
            q: Some("Gene & cell".into()),
            registry: Some("obo".into()),
            license: Some("cc".into()),
            limit: Some(2),
            offset: Some(1),
        })
        .await?;
    assert!(!list.access.admin);
    api.harvest_sources(&HarvestRequest {
        query: Some("gene".into()),
        ..HarvestRequest::registry("obo")
    })
    .await?;
    let error = api
        .load_source("books", &Recipe::single("go", "old", "urn:graph"))
        .await
        .unwrap_err();
    assert_eq!(error.status(), Some(409));
    assert_eq!(error.code(), Some("version-retired"));
    let mut states = vec![];
    let result = api
        .fetch_version_with_progress("go", "1+2", |t| {
            states.push((
                t.state.clone(),
                t.catalog_progress().map(|p| p.received_bytes),
            ))
        })
        .await?;
    assert_eq!(states, [("queued".into(), None), ("done".into(), Some(17))]);
    assert_eq!(result.version, "1+2");
    #[cfg(feature = "blocking")]
    tokio::task::spawn_blocking(move || {
        let client = sparkles_client::BlockingClient::new(url).unwrap();
        assert_eq!(
            client
                .catalog()
                .fetch_version("go", "1+2")
                .unwrap()
                .resource,
            "go"
        );
    })
    .await
    .unwrap();
    server.abort();
    Ok(())
}

#[tokio::test]
#[ignore = "requires SPARKLES_CLIENT_TEST_URL"]
async fn live_catalog_preview_and_search() -> sparkles_client::Result<()> {
    use sparkles_client::catalog::HarvestSource;
    let client = Client::new(std::env::var("SPARKLES_CLIENT_TEST_URL").unwrap())?;
    let api = client.catalog();
    let all = api.list_resources().await?;
    assert_eq!(api.list_sources().await?.access.admin, all.access.admin);
    assert!(
        api.search_resources(&Search {
            limit: Some(0),
            ..Default::default()
        })
        .await?
        .resources
        .is_empty()
    );
    let result = api
        .harvest_sources(&HarvestRequest {
            source: HarvestSource::Document {
                kind: "obo-foundry".into(),
                document: json!({"ontologies":[{"id":"go","title":"Gene ontology"},{"id":"x"}]})
                    .to_string(),
            },
            query: Some("gene".into()),
            limit: Some(1),
            offset: None,
        })
        .await?;
    assert_eq!(result.candidates[0].id, "go");
    let missing = uuid::Uuid::new_v4().to_string();
    let err = api
        .plan_load(&Recipe::single(&missing, "1", "urn:g"))
        .await
        .unwrap_err();
    assert_eq!(err.status(), Some(404));
    Ok(())
}

#[tokio::test]
async fn catalog_wait_stops_during_interval_and_in_flight_poll() {
    use sparkles_client::{CancellationToken, Error, WaitOptions};
    use std::time::{Duration, Instant};

    for blocking in [false, true] {
        if blocking && !cfg!(feature = "blocking") {
            continue;
        }
        for polling in [false, true] {
            for cancel in [false, true] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let url = format!("http://{}", listener.local_addr().unwrap());
                let polled = CancellationToken::new();
                let on_poll = polled.clone();
                let observed = CancellationToken::new();
                let on_progress = observed.clone();
                let app = Router::new()
                    .route(
                        "/api/v1/server/catalog/resources/go/versions/1/fetch",
                        post(|| async {
                            (
                                StatusCode::ACCEPTED,
                                Json(json!({
                                    "id":"42","kind":"source-fetch","dataset":"","state":"running",
                                    "startedAt":"now","cancellable":true
                                })),
                            )
                        }),
                    )
                    .route(
                        "/api/v1/server/tasks/42",
                        get(move || async move {
                            on_poll.cancel();
                            std::future::pending::<StatusCode>().await
                        }),
                    );
                let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
                let token = CancellationToken::new();
                let opts = WaitOptions {
                    interval: if polling {
                        Duration::ZERO
                    } else {
                        Duration::from_secs(30)
                    },
                    deadline: Instant::now()
                        + if cancel {
                            Duration::from_secs(5)
                        } else {
                            Duration::from_millis(500)
                        },
                    cancel: token.clone(),
                };
                let call = async move {
                    let callback = move |_: &sparkles_client::Task| on_progress.cancel();
                    #[cfg(feature = "blocking")]
                    if blocking {
                        return tokio::task::spawn_blocking(move || {
                            sparkles_client::BlockingClient::new(url)
                                .unwrap()
                                .catalog()
                                .with_wait(&opts)
                                .fetch_version_with_progress("go", "1", callback)
                        })
                        .await
                        .unwrap();
                    }
                    Client::new(url)
                        .unwrap()
                        .catalog()
                        .with_wait(&opts)
                        .fetch_version_with_progress("go", "1", callback)
                        .await
                };
                let stop = async {
                    observed.cancelled().await;
                    if polling {
                        polled.cancelled().await;
                    }
                    if cancel {
                        token.cancel();
                    }
                };
                let (result, ()) = tokio::time::timeout(Duration::from_secs(3), async {
                    tokio::join!(call, stop)
                })
                .await
                .expect("catalog wait stalled");
                assert_eq!(polled.is_cancelled(), polling);
                if cancel {
                    assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
                } else {
                    assert!(matches!(result, Err(Error::Deadline(_))), "{result:?}");
                }
                server.abort();
            }
        }
    }
}
