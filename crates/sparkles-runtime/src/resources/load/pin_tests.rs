use super::*;
use crate::resources::harvest::adapters::{Document, Read as _, Window, browse};
use crate::resources::harvest::{Adapter, Registry};
use crate::resources::{Distribution, VersionInput, task};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn state(dir: &Path) -> Arc<AppState> {
    let mut st = AppState::new(dir, Default::default(), Duration::from_secs(30)).unwrap();
    st.outbound.allow_private = true;
    Arc::new(st)
}

/// A registry whose document at `/N` has N bytes. Any other path is an HTTP 404.
async fn registry() -> String {
    serve(|_, path| Some("x".repeat(path.parse().ok()?))).await
}

/// A registry that answers a path, without its first `/`, with the document that `answer`
/// makes of the registry's address and the path, or else with an HTTP 404.
async fn serve(answer: impl Fn(&str, &str) -> Option<String> + Clone + Send + 'static) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let base = url.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (answer, base) = (answer.clone(), base.clone());
            tokio::spawn(async move {
                let mut head = Vec::new();
                while !head.ends_with(b"\r\n\r\n") {
                    head.push(socket.read_u8().await.unwrap());
                }
                let head = String::from_utf8(head).unwrap();
                let path = head.split(' ').nth(1).unwrap().trim_start_matches('/');
                let (status, body) = match answer(&base, path) {
                    Some(body) => ("200 OK", body),
                    None => ("404 Not Found", String::new()),
                };
                let answer = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                // a refused page closes its connections early
                let _ = socket.write_all(answer.as_bytes()).await;
            });
        }
    });
    url
}

/// Reads the documents of `paths` in one page of at most `page_bytes`.
async fn page(
    st: &Arc<AppState>,
    url: &str,
    paths: &[&str],
    page_bytes: usize,
) -> ApiResult<Vec<ApiResult<Document>>> {
    let (st, url) = (st.clone(), url.to_owned());
    let urls: Vec<_> = paths.iter().map(|p| format!("{url}/{p}")).collect();
    tokio::task::spawn_blocking(move || {
        let opts = WriteOptions::default();
        RegistryReader::new(&st, &url, false, page_bytes, &opts).read(&urls)
    })
    .await
    .unwrap()
}

fn code<T>(r: ApiResult<T>) -> (StatusCode, String) {
    let e = r.err().expect("a refusal");
    (e.0, e.1["code"].as_str().unwrap_or_default().to_owned())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_page_of_documents_keeps_its_credit_and_has_a_budget() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    let url = registry().await;
    let meter = st.admission.decoded_meter();

    // the documents count for as long as they are held, each on its own
    let mut documents = page(&st, &url, &["1000", "none", "3000"], 4000)
        .await
        .map_err(|e| e.1)
        .unwrap();
    assert!(documents[1].is_err());
    assert_eq!(meter.used(), 4000);
    let last = documents.pop().unwrap().map_err(|e| e.1).unwrap();
    assert_eq!(last.len(), 3000);
    drop(documents);
    assert_eq!(meter.used(), 3000);
    // the value that was made of a document takes its credit over
    let size = last.try_map(|text| Ok::<_, ()>(text.len())).unwrap();
    assert_eq!((*size, meter.used()), (3000, 3000));
    drop(size);
    assert_eq!(meter.used(), 0);

    // each of these fits, and all of them together do not
    let refused = page(&st, &url, &["1500", "1500", "1500"], 4000).await;
    let expected = (
        StatusCode::BAD_GATEWAY,
        "registry-answer-too-large".to_owned(),
    );
    assert_eq!(code(refused), expected);
    assert_eq!(meter.used(), 0);

    // other work holds all but 2000 bytes of the server's allowance
    let held = meter
        .reserve(usize::try_from(meter.limit()).unwrap() - 2000)
        .unwrap();
    let refused = page(&st, &url, &["1500", "1500"], 4000).await;
    let expected = (
        StatusCode::SERVICE_UNAVAILABLE,
        "source-staging-busy".to_owned(),
    );
    assert_eq!(code(refused), expected);
    assert_eq!(meter.used(), meter.limit() - 2000);
    drop(held);
    assert!(page(&st, &url, &["1500", "1500"], 4000).await.is_ok());
    assert_eq!(meter.used(), 0);
}

/// The list of a registry and the details of its entries are separate reads of one preview,
/// and they share its budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_and_its_details_share_the_budget_of_a_preview() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    // every document has 1500 bytes
    let url = serve(|base, path| {
        let document = match path {
            "vocabulary/list" => r#"[{"prefix": "a"}, {"prefix": "b"}]"#.to_owned(),
            "ontologies?display=acronym,name" => {
                r#"[{"acronym": "a"}, {"acronym": "b"}]"#.to_owned()
            }
            "files" => serde_json::json!([
                {"type": "file", "name": "Qleverfile.a", "download_url": format!("{base}/file/a")},
                {"type": "file", "name": "Qleverfile.b", "download_url": format!("{base}/file/b")},
            ])
            .to_string(),
            path if path.starts_with("file/") => "[data]\nDESCRIPTION = read".to_owned(),
            path if path.starts_with("vocabulary/info?") => {
                r#"{"descriptions": [{"value": "read", "lang": "en"}]}"#.to_owned()
            }
            path if path.contains("/latest_submission?") => r#"{"description": "read"}"#.to_owned(),
            _ => return None,
        };
        Some(format!("{document:<1500}"))
    })
    .await;
    let preview = |kind, path: &str, page_bytes| {
        let (st, endpoint) = (st.clone(), format!("{url}{path}"));
        tokio::task::spawn_blocking(move || {
            let registry = Registry {
                kind: Some(kind),
                endpoint: Some(endpoint.clone()),
                ..Default::default()
            };
            let window = Window {
                query: "",
                offset: 0,
                limit: None,
            };
            let opts = WriteOptions::default();
            let reader = RegistryReader::new(&st, &endpoint, false, page_bytes, &opts);
            browse(&registry, window, &reader).map(|p| serde_json::to_value(p).unwrap())
        })
    };
    for (kind, path) in [
        (Adapter::Lov, ""),
        (Adapter::Ontoportal, ""),
        (Adapter::Qleverfiles, "/files"),
    ] {
        let whole = preview(kind, path, 4500).await.unwrap();
        let whole = whole.map_err(|e| e.1).unwrap();
        for entry in [0, 1] {
            assert_eq!(
                whole["candidates"][entry]["description"], "read",
                "{kind:?}"
            );
        }
        // the list fits, and so do the details without it
        let refused = preview(kind, path, 4499).await.unwrap();
        let expected = (
            StatusCode::BAD_GATEWAY,
            "registry-answer-too-large".to_owned(),
        );
        assert_eq!(code(refused), expected, "{kind:?}");
        assert_eq!(st.admission.decoded_meter().used(), 0);
    }
}

fn unpinned_version(st: &AppState) -> Pin {
    let input =
        serde_json::from_value(serde_json::json!({"kind": "source", "title": "Open"})).unwrap();
    let version = VersionInput {
        version: "1".into(),
        distributions: vec![file(None)],
        ..Default::default()
    };
    st.resources
        .admin()
        .create("open", input, vec![version], "user:alice")
        .unwrap();
    Pin {
        resource: "open".into(),
        version: "1".into(),
    }
}

fn file(sha256: Option<String>) -> Distribution {
    Distribution {
        url: "https://origin.example/a.nt".into(),
        media_type: None,
        byte_size: sha256.as_ref().map(|_| 7),
        sha256,
    }
}

fn digest_of(st: &AppState, pin: &Pin) -> Option<String> {
    let catalog = st.resources.read().unwrap();
    let resource = crate::resources::find(&catalog, &pin.resource).unwrap();
    let version = resource.version(&pin.version).unwrap();
    version.input.distributions[0].sha256.clone()
}

/// The order of a cancellation and the publication decides between them, and nothing is
/// left in between.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pin_ends_cancellation_right_before_it_is_written() {
    let dir = tempfile::tempdir().unwrap();
    let st = state(dir.path());
    let pin = unpinned_version(&st);
    let sha256 = "a".repeat(64);
    let publish = |cancel_first: bool| {
        let (state, pin, found) = (st.clone(), pin.clone(), file(Some(sha256.clone())));
        let (tell, told) = std::sync::mpsc::channel();
        let (name, named) = std::sync::mpsc::channel::<String>();
        let started = st.start_task_by(task::PIN, "", None, move |task| {
            let id = named.recv()?;
            let cancel = || state.cancel_task(&id).unwrap().is_ok();
            let done =
                state
                    .resources
                    .admin()
                    .pin(&pin, std::slice::from_ref(&found), "user:bob", || {
                        let early = cancel_first && cancel();
                        let begun = task.begin_publication().is_ok();
                        // a cancellation that comes now is too late
                        tell.send((early, begun, !cancel_first && cancel()))
                            .unwrap();
                        if begun {
                            Ok(())
                        } else {
                            Err(crate::resources::Error::Invalid("cancelled".into()))
                        }
                    });
            tell.send((done.is_ok(), true, true)).unwrap();
            Ok(String::new())
        });
        name.send(started.id).unwrap();
        let next = || told.recv_timeout(Duration::from_secs(20)).unwrap();
        (next(), next().0)
    };
    assert_eq!(publish(true), ((true, false, false), false));
    assert_eq!(digest_of(&st, &pin), None);
    assert_eq!(publish(false), ((false, true, false), true));
    assert_eq!(digest_of(&st, &pin), Some(sha256));
}
