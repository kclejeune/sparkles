//! A dry run reaches only a server that advertises it on the write's own route. Any other
//! server would ignore `dryRun` and commit.
use axum::{
    Router,
    body::Bytes,
    http::{Method, StatusCode, Uri},
};
use serde_json::{Value, json};
use sparkles_client::{
    CancellationToken, Client, Dataset, Error, Graph, Load, PatchBody, PatchFormat, RdfBody,
    RdfFormat, Receipt, Result, UpdateOptions, UploadOptions, UploadPart, WriteOptions,
};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

const DISCOVERY: &str = "/api/v1/openapi.json";
const WRITES: [(&str, &str); 6] = [
    ("post", "/{ds}/update"),
    ("put", "/{ds}/data"),
    ("post", "/{ds}/data"),
    ("delete", "/{ds}/data"),
    ("post", "/api/v1/datasets/{ds}/patch"),
    ("post", "/api/v1/datasets/{ds}/upload"),
];

type Log = Arc<Mutex<Vec<(Method, Uri)>>>;

/// A server that answers discovery with `openapi`, or 404 without one, and every write with
/// an empty object.
async fn server(openapi: Option<Value>) -> (Client, Log) {
    let log = Log::default();
    let seen = log.clone();
    let app = Router::new().fallback(move |method: Method, uri: Uri, _: Bytes| {
        seen.lock().unwrap().push((method, uri.clone()));
        let reply = match &openapi {
            _ if uri.path() != DISCOVERY => (StatusCode::OK, "{}".to_owned()),
            Some(doc) => (StatusCode::OK, doc.to_string()),
            None => (StatusCode::NOT_FOUND, String::new()),
        };
        async move { reply }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::new(format!("http://{}", listener.local_addr().unwrap())).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (client, log)
}

/// A description that names `dryRun` on every write except `missing`.
fn description(missing: Option<(&str, &str)>) -> Value {
    let mut doc = json!({
        "paths": {},
        "components": { "parameters": { "dryRun": { "name": "dryRun", "in": "query" } } },
    });
    for (method, path) in WRITES {
        let parameters = if missing == Some((method, path)) {
            // neither another parameter nor a header of that name is a preview
            json!([{ "name": "timeout", "in": "query" }, { "name": "dryRun", "in": "header" }])
        } else {
            json!([{ "$ref": "#/components/parameters/dryRun" }])
        };
        doc["paths"][path][method] = json!({ "parameters": parameters });
    }
    doc
}

fn rdf() -> RdfBody {
    RdfBody::bytes("<urn:s> <urn:p> <urn:o> .\n", RdfFormat::NTriples)
}

fn patch() -> Load {
    Load::Patch(PatchBody::bytes(
        "A <urn:s> <urn:p> <urn:o> .\n",
        PatchFormat::Text,
    ))
}

fn parts() -> Vec<UploadPart> {
    vec![UploadPart::bytes("a.nt", "<urn:s> <urn:p> <urn:o> .\n")]
}

/// The dry run of the write at `index` of [`WRITES`].
async fn preview(ds: &Dataset, index: usize) -> Result<Receipt> {
    let write = WriteOptions::new().dry_run();
    let upload = UploadOptions::new().dry_run();
    match index {
        0 => {
            ds.update_with("CLEAR DEFAULT", &UpdateOptions::new().dry_run())
                .await
        }
        1 => ds.put_graph_with(Graph::Default, rdf(), &write).await,
        2 => ds.post_graph_with(Graph::Default, rdf(), &write).await,
        3 => ds.delete_graph_with(Graph::Default, &write).await,
        4 => ds.load_with(patch(), &upload).await,
        _ => ds.upload(parts(), &upload).await,
    }
}

fn refused<T: std::fmt::Debug>(result: Result<T>) {
    match result {
        Err(Error::Config(message)) => {
            assert!(message.contains("does not advertise"), "{message}")
        }
        other => panic!("{other:?}"),
    }
}

fn only_discovery(log: &Log, requests: usize) {
    let log = log.lock().unwrap();
    assert_eq!(log.len(), requests, "{log:?}");
    for (method, uri) in log.iter() {
        assert_eq!((method, uri.path()), (&Method::GET, DISCOVERY), "{log:?}");
    }
}

#[tokio::test]
async fn dry_runs_send_no_write_to_a_server_without_them() {
    for (index, write) in WRITES.into_iter().enumerate() {
        // no description at all, and one that has previews only on the other routes
        for openapi in [None, Some(description(Some(write)))] {
            let (client, log) = server(openapi).await;
            refused(preview(&client.dataset("ds"), index).await);
            only_discovery(&log, 1);
        }
        let (client, log) = server(Some(description(None))).await;
        // the reply is no preview report, which only some writes check
        let _ = preview(&client.dataset("ds"), index).await;
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 2, "{log:?}");
        let (method, uri) = &log[1];
        assert_eq!(method.as_str(), write.0.to_ascii_uppercase());
        assert_eq!(uri.path(), write.1.replace("{ds}", "ds"));
        assert!(uri.query().unwrap().contains("dryRun=true"), "{uri}");
    }
}

/// Parameters count only for an operation that the description has, and a reference only
/// when it leads to the query parameter.
#[tokio::test]
async fn incomplete_descriptions_advertise_no_dry_run() {
    for (index, (method, path)) in WRITES.into_iter().enumerate() {
        let mut absent = description(None);
        let item = absent["paths"][path].as_object_mut().unwrap();
        item.remove(method);
        item.insert(
            "parameters".into(),
            json!([{ "$ref": "#/components/parameters/dryRun" }]),
        );
        let mut unresolved = description(None);
        unresolved["components"] = json!({});
        let mut header = description(None);
        header["components"]["parameters"]["dryRun"]["in"] = json!("header");
        for doc in [absent, unresolved, header] {
            let (client, log) = server(Some(doc)).await;
            refused(preview(&client.dataset("ds"), index).await);
            only_discovery(&log, 1);
        }
        // an operation inherits the parameters of its path
        let mut inherited = description(Some((method, path)));
        inherited["paths"][path]["parameters"] = json!([{ "name": "dryRun", "in": "query" }]);
        let (client, log) = server(Some(inherited)).await;
        let _ = preview(&client.dataset("ds"), index).await;
        assert_eq!(log.lock().unwrap().len(), 2);
    }
}

/// A discovery that fails is not an answer, and a real write needs none.
#[tokio::test]
async fn failed_discovery_stops_a_dry_run_and_writes_skip_it() {
    let (client, log) = server(Some(json!([]))).await;
    let ds = client.dataset("ds");
    assert!(matches!(preview(&ds, 0).await, Err(Error::Parse { .. })));
    only_discovery(&log, 1);
    let _ = ds.update("CLEAR DEFAULT").await;
    assert_eq!(log.lock().unwrap().len(), 2);
    assert_eq!(log.lock().unwrap()[1].1.path(), "/ds/update");
}

#[tokio::test]
async fn cancellation_and_deadlines_cover_the_discovery() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let client = Client::new(format!("http://{}", listener.local_addr().unwrap())).unwrap();
    let ds = client.dataset("ds");
    // the listener never answers, so only the call's own controls end it
    let cancel = CancellationToken::new();
    cancel.cancel();
    let opts = UpdateOptions::new().dry_run().cancel(cancel);
    assert!(matches!(
        ds.update_with("CLEAR DEFAULT", &opts).await,
        Err(Error::Cancelled)
    ));
    let opts = UpdateOptions::new()
        .dry_run()
        .deadline(Duration::from_millis(50));
    assert!(matches!(
        ds.update_with("CLEAR DEFAULT", &opts).await,
        Err(Error::Deadline(_))
    ));
}

#[cfg(feature = "blocking")]
#[tokio::test(flavor = "multi_thread")]
async fn blocking_dry_runs_send_no_write_to_a_server_without_them() {
    let (client, log) = server(Some(json!({ "paths": {} }))).await;
    tokio::task::spawn_blocking(move || {
        let client = sparkles_client::blocking::Client::from_async(client).unwrap();
        let ds = client.dataset("ds");
        let write = WriteOptions::new().dry_run();
        let upload = UploadOptions::new().dry_run();
        refused(ds.update_with("CLEAR DEFAULT", &UpdateOptions::new().dry_run()));
        refused(ds.put_graph_with(Graph::Default, rdf(), &write));
        refused(ds.post_graph_with(Graph::Default, rdf(), &write));
        refused(ds.delete_graph_with(Graph::Default, &write));
        refused(ds.put_dataset(rdf(), &write));
        refused(ds.load_with(patch(), &upload));
        refused(ds.upload(parts(), &upload));
    })
    .await
    .unwrap();
    only_discovery(&log, 7);
}
