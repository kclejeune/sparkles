//! Archive transfers between two servers: `GET /api/v1/datasets/{ds}/archive` as a task on the source,
//! remote clones and archive uploads on the destination, and how each side ends when the
//! other fails.

use super::*;
use axum::body::Bytes;
use sparkles_runtime::state::{EXPORT_TASK, Task};
use std::net::SocketAddr;
use std::path::Path;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

const WAIT: Duration = Duration::from_secs(60);
const DATA: &str = "@prefix ex: <http://ex.org/> .
ex:x ex:p _:b . ex:x ex:name \"Zoë\"@fr .
GRAPH ex:g { _:b ex:q 1 . ex:y ex:q <<( ex:a ex:b _:b )>> }
GRAPH _:named { ex:z ex:q 2 }
";

fn state(dir: &Path, tune: impl FnOnce(&mut AppState)) -> Arc<AppState> {
    open_app_state(dir, StoreOptions::default(), |st| {
        st.outbound.allow_private = true;
        tune(st);
    })
}

fn source(dir: &Path, data: &str, tune: impl FnOnce(&mut AppState)) -> Arc<AppState> {
    let st = state(dir, tune);
    let ds = st.create("prod", DbType::Persistent).unwrap();
    load_rdf(&ds.store, data, oxrdfio::RdfFormat::TriG);
    st
}

/// An archive of these quads is larger than every buffer between a producer and a reader
/// that stopped: the response channel and the socket buffers of a loopback connection.
fn large() -> String {
    literals(1000)
}

/// About `n` times 16 KiB of data.
fn literals(n: usize) -> String {
    let literal = "x".repeat(16 << 10);
    (0..n)
        .map(|i| format!("<urn:s{i}> <urn:p> \"{i}{literal}\" .\n"))
        .collect()
}

async fn listen(app: Router) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    let service = app.into_make_service_with_connect_info::<sparkles_runtime::auth::Peer>();
    tokio::spawn(async move { axum::serve(l, service).await });
    addr
}

/// What a [`proxy`] does once it has passed on the first bytes of a response.
#[derive(Clone)]
enum After {
    /// Close both connections.
    Cut,
    /// Pass nothing on, and close the source's connection when the client leaves.
    Stall,
    /// Pass nothing on, and keep the source's connection open until notified.
    Hold(Arc<Notify>),
    /// Wait until notified, then pass on the rest.
    Resume(Arc<Notify>),
}

/// A proxy in front of the source at `target`. `reached` is notified once `limit` bytes
/// of a response have been passed on.
async fn proxy(target: SocketAddr, limit: usize, after: After, reached: Arc<Notify>) -> SocketAddr {
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    tokio::spawn(async move {
        while let Ok((client, _)) = l.accept().await {
            let (after, reached) = (after.clone(), reached.clone());
            tokio::spawn(async move {
                let _ = relay(client, target, limit, after, &reached).await;
            });
        }
    });
    addr
}

async fn relay(
    mut client: TcpStream,
    target: SocketAddr,
    limit: usize,
    after: After,
    reached: &Notify,
) -> std::io::Result<()> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        head.push(client.read_u8().await?);
    }
    let socket = tokio::net::TcpSocket::new_v4()?;
    // a small window, so that a stalled reader soon stops the source
    socket.set_recv_buffer_size(32 << 10)?;
    let mut upstream = socket.connect(target).await?;
    upstream.write_all(&head).await?;
    tokio::io::copy(&mut (&mut upstream).take(limit as u64), &mut client).await?;
    reached.notify_one();
    match after {
        After::Cut => {}
        After::Stall => while client.read(&mut [0; 64]).await? != 0 {},
        After::Hold(release) => release.notified().await,
        After::Resume(release) => {
            release.notified().await;
            tokio::io::copy(&mut upstream, &mut client).await?;
        }
    }
    Ok(())
}

fn find(st: &AppState, kind: &str) -> Option<Task> {
    st.tasks.lock().iter().rfind(|t| t.kind == kind).cloned()
}

async fn eventually(what: &str, mut f: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < WAIT, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

async fn ended(st: &AppState, id: &str) -> Task {
    wait_task_done(st, id, WAIT, Duration::from_millis(5)).await
}

/// The end of the source's latest export task.
async fn export_ended(st: &AppState) -> Task {
    eventually("an export task", || find(st, EXPORT_TASK).is_some()).await;
    ended(st, &find(st, EXPORT_TASK).unwrap().id).await
}

/// Start a clone of `addr`'s `prod` into `copy`, and give back the task's id.
async fn remote_clone(app: &Router, addr: SocketAddr, more: &str) -> String {
    let r = post_json_body(
        app,
        "/api/v1/datasets/prod/clone",
        format!(r#"{{"name":"copy","remote":{{"url":"http://{addr}/prod"{more}}}}}"#),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    r.json()["id"].as_str().unwrap().to_owned()
}

fn upload(body: Body) -> Request<Body> {
    Request::post("/api/v1/datasets/prod/clone?name=copy")
        .header(header::CONTENT_TYPE, sparkles::cloning::ARCHIVE_MEDIA_TYPE)
        .body(body)
        .unwrap()
}

fn archive(st: &AppState) -> Vec<u8> {
    let mut wire = Vec::new();
    let ds = st.get("prod").unwrap();
    ds.store
        .export_archive(&mut wire, &Default::default())
        .unwrap();
    wire
}

/// The destination published nothing, kept no file and released the name.
fn nothing_left(st: &AppState) {
    assert!(st.get("copy").is_none());
    assert!(st.reserved_by("copy").is_none());
    if let Ok(files) = std::fs::read_dir(st.data_dir.join("databases")) {
        let names: Vec<_> = files.map(|f| f.unwrap().file_name()).collect();
        assert!(names.is_empty(), "{names:?}");
    }
}

/// The spooled bodies this process has open.
#[cfg(target_os = "linux")]
fn spooled() -> Vec<std::path::PathBuf> {
    std::fs::read_dir("/proc/self/fd")
        .unwrap()
        .filter_map(|f| std::fs::read_link(f.ok()?.path()).ok())
        .filter(|p| {
            p.exists()
                && p.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("sparkles-body-"))
        })
        .collect()
}

/// An upload that sends `first` and then stays open while the sender lives.
fn open_upload(first: Vec<u8>) -> (tokio::sync::mpsc::Sender<std::io::Result<Bytes>>, Body) {
    let (tx, rx) = tokio::sync::mpsc::channel(4);
    tx.try_send(Ok(first.into())).unwrap();
    let body = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv().await.map(|item| (item, rx))
    });
    (tx, Body::from_stream(body))
}

fn quads(store: &sparkles::store::Store) -> Vec<String> {
    let snapshot = store.snapshot();
    let mut lines = Vec::new();
    snapshot
        .for_each_quad(|q| {
            lines.push(sparkles::annotations::nquads_line(
                &snapshot.quad_to_terms(q).unwrap(),
            ));
            Ok(())
        })
        .unwrap();
    lines.sort();
    lines
}

/// A chosen branch and commit arrives the same through a remote clone, an uploaded
/// archive and an archive imported offline.
#[tokio::test]
async fn transfers_match_an_offline_archive_and_keep_the_lineage() {
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = source(a_dir.path(), DATA, |_| {});
    let main = a.get("prod").unwrap();
    main.store.set_prefix("ex", "http://ex.org/").unwrap();
    main.store
        .create_branch("dev", &Default::default())
        .unwrap();
    let dev = main.store.branch("dev").unwrap();
    let turtle = oxrdfio::RdfFormat::Turtle;
    load_rdf(&dev, "<urn:kept> <urn:p> _:dev .", turtle);
    let cut = dev.snapshot().commit;
    let expected = quads(&dev);
    load_rdf(&dev, "<urn:later> <urn:p> 1 .", turtle);
    load_rdf(&main.store, "<urn:main> <urn:p> 1 .", turtle);
    let (owner, branch) = (main.store.dataset_id(), dev.branch_id());
    assert_ne!(owner, branch);
    let a_app = router(a.clone());
    // the branch has settings of its own, which the copies take
    let keep_for = |store: &sparkles::store::Store, seconds: u64| {
        let setting = serde_json::json!({ "disk": true, "diskMb": 2, "ttlSeconds": seconds });
        store
            .set_service_cache_settings(Some(serde_json::from_value(setting).unwrap()))
            .unwrap();
    };
    keep_for(&main.store, 99);
    keep_for(&dev, 17);
    let addr = listen(a_app.clone()).await;

    let b = state(b_dir.path(), |_| {});
    let b_app = router(b.clone());
    let more = format!(r#","branch":"dev","at":"commit:{cut}""#);
    let id = remote_clone(&b_app, addr, &more).await;
    let task = ended(&b, &id).await;
    assert_eq!(task.state, "done", "{task:?}");
    assert_eq!(
        task.detail.unwrap()["forkedFrom"],
        serde_json::json!({ "id": owner, "seq": cut })
    );
    let export = export_ended(&a).await;
    assert_eq!(export.state, "done", "{export:?}");
    assert_eq!(export.dataset, "prod");
    assert_eq!(export.branches, [("dev".to_owned(), branch)]);
    assert!(!export.cancellable);

    let wire = get_uri(
        &a_app,
        &format!("/api/v1/datasets/prod/archive?branch=dev&at=commit:{cut}"),
    )
    .await;
    assert_eq!(wire.status, StatusCode::OK, "{}", wire.text());
    let export = export_ended(&a).await;
    assert_eq!(export.detail.unwrap()["bytes"], wire.body.len() as u64);
    let mut request = upload(Body::from(wire.body.clone()));
    *request.uri_mut() = "/api/v1/datasets/prod/clone?name=uploaded".parse().unwrap();
    let r = send(&b_app, request).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = ended(&b, r.json()["id"].as_str().unwrap()).await;
    assert_eq!(task.state, "done", "{task:?}");

    let offline_dir = b_dir.path().join("offline");
    let mut offline_wire = Vec::new();
    dev.export_archive(
        &mut offline_wire,
        &sparkles::store::CloneOptions {
            at: Some(sparkles::history::At::Commit(cut)),
            ..Default::default()
        },
    )
    .unwrap();
    sparkles::cloning::import_archive(
        offline_wire.as_slice(),
        &offline_dir,
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    let offline = sparkles::store::Store::open(&offline_dir, Default::default()).unwrap();

    let origin = |dir: &Path| {
        let mut origin: J =
            serde_json::from_slice(&std::fs::read(dir.join("origin.json")).unwrap()).unwrap();
        origin.as_object_mut().unwrap().remove("clonedAt");
        origin
    };
    let settings = |dir: &Path| std::fs::read_to_string(dir.join("service-cache.json")).unwrap();
    let expected_settings = settings(&offline_dir);
    let expected_origin = origin(&offline_dir);
    assert_eq!(expected_origin["source"]["branchId"], branch.to_string());
    let mut ids = vec![owner, branch, offline.dataset_id()];
    for name in ["copy", "uploaded"] {
        let ds = b.get(name).unwrap();
        assert_eq!(quads(&ds.store), expected, "{name}");
        assert_eq!(ds.store.prefixes(), offline.prefixes(), "{name}");
        let forked = ds.store.forked_from().unwrap();
        assert_eq!((forked.id, forked.seq), (owner, cut), "{name}");
        let dir = b_dir.path().join("databases").join(name);
        assert_eq!(origin(&dir), expected_origin, "{name}");
        assert_eq!(settings(&dir), expected_settings, "{name}");
        let cache = get_json(
            &b_app,
            &format!("/api/v1/datasets/{name}/settings/service-cache"),
        )
        .await;
        assert_eq!(cache["ttlSeconds"], 17, "{name}");
        // the lineage goes on from a new root
        assert_eq!(ds.store.snapshot().commit, 0, "{name}");
        ids.push(ds.store.dataset_id());
    }
    assert_eq!(quads(&offline), expected);
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), 5, "every copy has an id of its own");
}

#[tokio::test]
async fn cancelling_a_remote_clone_cancels_the_source_export() {
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = source(a_dir.path(), &literals(1700), |_| {});
    let reached = Arc::new(Notify::new());
    let direct = listen(router(a.clone())).await;
    let limit = crate::SPOOL_AFTER + (1 << 20);
    let addr = proxy(direct, limit, After::Stall, reached.clone()).await;
    let b = state(b_dir.path(), |_| {});
    let app = router(b.clone());
    let id = remote_clone(&app, addr, "").await;
    reached.notified().await;
    let export = find(&a, EXPORT_TASK).unwrap();
    assert!(export.active() && export.cancellable, "{export:?}");
    #[cfg(target_os = "linux")]
    let files = {
        eventually("the spooled archive", || !spooled().is_empty()).await;
        spooled()
    };

    let r = send(
        &app,
        empty_req("POST", &format!("/api/v1/server/tasks/{id}/cancel")),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(ended(&b, &id).await.state, "cancelled");
    nothing_left(&b);
    let export = ended(&a, &export.id).await;
    assert_eq!(export.state, "cancelled", "{export:?}");
    #[cfg(target_os = "linux")]
    eventually("the spooled archive to go", || {
        files.iter().all(|f| !f.exists())
    })
    .await;

    // the name is free, and the source still answers
    let id = remote_clone(&app, direct, "").await;
    let task = ended(&b, &id).await;
    assert_eq!(task.state, "done", "{task:?}");
}

/// The source stops at the clone's deadline although it never sees the clone's server
/// leave and its own default is far longer.
#[tokio::test]
async fn a_clone_and_its_source_export_share_one_deadline() {
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = source(a_dir.path(), &large(), |st| {
        st.default_timeout = Duration::from_secs(600);
        st.stream_idle_timeout = Duration::from_secs(600);
    });
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let after = After::Hold(release.clone());
    let direct = listen(router(a.clone())).await;
    let addr = proxy(direct, 128 << 10, after, reached).await;
    let b = state(b_dir.path(), |st| {
        st.default_timeout = Duration::from_secs(2)
    });
    let id = remote_clone(&router(b.clone()), addr, "").await;
    let task = ended(&b, &id).await;
    let timeout = sparkles::Error::Timeout.to_string();
    assert_eq!(task.state, "failed");
    assert_eq!(task.message.as_ref(), Some(&timeout));
    nothing_left(&b);
    let export = export_ended(&a).await;
    assert_eq!(export.state, "failed", "{export:?}");
    assert_eq!(export.message, Some(timeout));
    release.notify_one();
}

/// `timeout` replaces the server's default within `--max-timeout`.
#[tokio::test]
async fn an_export_takes_the_deadline_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let st = source(dir.path(), &large(), |st| {
        st.default_timeout = Duration::from_millis(500);
        st.limits.max_timeout = Some(Duration::from_secs(60));
    });
    let app = router(st.clone());
    for (query, expected) in [("", "failed"), ("?timeout=50", "done")] {
        let request = empty_req("GET", &format!("/api/v1/datasets/prod/archive{query}"));
        let r = app.clone().oneshot(request).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(800)).await;
        let body = axum::body::to_bytes(r.into_body(), usize::MAX).await;
        assert_eq!(body.is_ok(), expected == "done", "{query}");
        assert_eq!(export_ended(&st).await.state, expected, "{query}");
    }
    // a deadline that passes before the export starts is an error status without a task
    let last = find(&st, EXPORT_TASK).unwrap().id;
    let r = get_uri(&app, "/api/v1/datasets/prod/archive?timeout=0.000001").await;
    assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.text());
    assert_eq!(r.json()["timeoutSeconds"], 0.000001);
    assert_eq!(find(&st, EXPORT_TASK).unwrap().id, last);
}

/// An export waits for query memory within its own deadline, which does not start again
/// once the memory is free. A request body, which an export ignores, does not extend it.
#[tokio::test]
async fn an_exports_deadline_includes_its_wait_for_memory() {
    let dir = tempfile::tempdir().unwrap();
    let timeout = Duration::from_secs(600);
    // the bulk load of the data reserves at least 128 MiB of the pool
    let memory = Some(256 << 20);
    let mut st =
        AppState::with_memory(dir.path(), StoreOptions::default(), timeout, memory).unwrap();
    st.admission.wait = timeout;
    st.stream_idle_timeout = timeout;
    let st = Arc::new(st);
    let ds = st.create("prod", DbType::Persistent).unwrap();
    load_rdf(&ds.store, &large(), oxrdfio::RdfFormat::TriG);
    let app = router(st.clone());
    let pool = st.catalog.pool().unwrap();

    // the memory stays in use: the deadline ends the wait, and no export starts
    let held = pool.try_grant(pool.capacity()).unwrap();
    let unfinished = futures_util::stream::pending::<Result<Bytes, std::io::Error>>();
    for body in [Body::empty(), Body::from_stream(unfinished)] {
        let mut request = empty_req("GET", "/api/v1/datasets/prod/archive?timeout=0.3");
        *request.body_mut() = body;
        let r = tokio::time::timeout(WAIT, send(&app, request));
        let r = r.await.expect("an answer at the deadline");
        assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.text());
        assert_eq!(r.json()["timeoutSeconds"], 0.3);
        assert_eq!(pool.waiting(), 0);
        assert!(find(&st, EXPORT_TASK).is_none());
    }

    // the memory is freed after 3 of 5 seconds: the unread export has the other 2
    let start = Instant::now();
    let request = empty_req("GET", "/api/v1/datasets/prod/archive?timeout=5");
    let waiting = tokio::spawn(app.clone().oneshot(request));
    eventually("a waiting export", || pool.waiting() == 1).await;
    tokio::time::sleep_until((start + Duration::from_secs(3)).into()).await;
    assert!(find(&st, EXPORT_TASK).is_none());
    drop(held);
    let r = waiting.await.unwrap().unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let task = export_ended(&st).await;
    let took = start.elapsed();
    assert_eq!(task.state, "failed", "{task:?}");
    assert_eq!(task.message, Some(sparkles::Error::Timeout.to_string()));
    // a deadline that started after the wait would pass at 8 seconds
    assert!(took < Duration::from_millis(7500), "{took:?}");
    let body = axum::body::to_bytes(r.into_body(), usize::MAX).await;
    assert!(body.is_err());
}

#[tokio::test]
async fn an_export_stops_with_its_task_and_with_its_client() {
    let dir = tempfile::tempdir().unwrap();
    let st = source(dir.path(), &large(), |st| {
        // an export takes no task slot
        st.task_queue.set_max(1);
    });
    let gate = Arc::new(std::sync::Barrier::new(2));
    let held = gate.clone();
    let busy = st.start_task("compact", "other", move |_| {
        held.wait();
        Ok("done".into())
    });
    let app = router(st.clone());
    let open = || async {
        let request = empty_req("GET", "/api/v1/datasets/prod/archive");
        let r = app.clone().oneshot(request).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        let task = find(&st, EXPORT_TASK).unwrap();
        assert_eq!(task.state, "running");
        (r.into_body(), task.id)
    };
    let (body, id) = open().await;
    let r = send(
        &app,
        empty_req("POST", &format!("/api/v1/server/tasks/{id}/cancel")),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert!(axum::body::to_bytes(body, usize::MAX).await.is_err());
    assert_eq!(ended(&st, &id).await.state, "cancelled");

    let (body, id) = open().await;
    drop(body);
    assert_eq!(ended(&st, &id).await.state, "cancelled");
    gate.wait();
    assert_eq!(ended(&st, &busy.id).await.state, "done");
}

/// Exports have slots of their own. One over the limit is refused at once, whatever the
/// task slots are, and a slot is free again once its export has ended.
#[tokio::test]
async fn exports_are_admitted_apart_from_tasks() {
    let dir = tempfile::tempdir().unwrap();
    let st = source(dir.path(), &large(), |st| {
        st.exports.set_max(2);
        st.task_queue.set_max(8);
    });
    let app = router(st.clone());
    let open = || async {
        let request = empty_req("GET", "/api/v1/datasets/prod/archive");
        app.clone().oneshot(request).await.unwrap()
    };
    let (first, second) = (open().await, open().await);
    for r in [&first, &second] {
        assert_eq!(r.status(), StatusCode::OK);
    }
    let (r, headers) = send_h(&app, empty_req("GET", "/api/v1/datasets/prod/archive")).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(headers[header::RETRY_AFTER], "5");
    assert_eq!(r.json()["code"], "export-busy");
    let exports = |st: &AppState| {
        let tasks = st.tasks.lock();
        tasks.iter().filter(|t| t.kind == EXPORT_TASK).count()
    };
    assert_eq!(exports(&st), 2, "the refused export left no task");
    assert_eq!(st.task_queue.counts(), (0, 0));

    drop(first);
    eventually("a free export slot", || st.exports.running() == 1).await;
    let third = open().await;
    assert_eq!(third.status(), StatusCode::OK);
    drop((second, third));
    eventually("the end of the exports", || st.exports.running() == 0).await;
}

/// The rate limiter admits an export as a query, like a read of the whole dataset.
#[test]
fn an_export_is_a_query_for_the_rate_limiter() {
    use sparkles_runtime::ratelimit::{Class, classify};
    let uri: axum::http::Uri = "/api/v1/datasets/prod/archive".parse().unwrap();
    let class = classify(
        Some("/api/v1/datasets/{ds}/archive"),
        &axum::http::Method::GET,
        &uri,
        &Default::default(),
    );
    assert_eq!(class, Some(Class::Query));
}

/// An archive that is complete but unread ends with its task.
#[tokio::test]
async fn cancelling_an_export_withdraws_its_queued_archive() {
    let dir = tempfile::tempdir().unwrap();
    // over the size that is sent whole, and small enough to queue to its last byte
    let st = source(dir.path(), &literals(80), |st| {
        st.stream_idle_timeout = Duration::from_secs(600);
    });
    let app = router(st.clone());
    let request = empty_req("GET", "/api/v1/datasets/prod/archive");
    let r = app.clone().oneshot(request).await.unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let task = find(&st, EXPORT_TASK).unwrap();
    assert!(task.active(), "{task:?}");
    let answer = send(
        &app,
        empty_req("POST", &format!("/api/v1/server/tasks/{}/cancel", task.id)),
    )
    .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED, "{}", answer.text());
    assert_eq!(ended(&st, &task.id).await.state, "cancelled");
    let body = axum::body::to_bytes(r.into_body(), usize::MAX).await;
    assert!(body.is_err(), "the archive was still sent");
}

/// A shutdown ends an export whose whole archive waits for its reader, small or streamed.
#[tokio::test]
async fn a_shutdown_withdraws_an_unread_archive() {
    use futures_util::StreamExt;
    for data in [DATA.to_owned(), literals(80)] {
        let dir = tempfile::tempdir().unwrap();
        let st = source(dir.path(), &data, |st| {
            st.stream_idle_timeout = Duration::from_secs(600);
        });
        let request = empty_req("GET", "/api/v1/datasets/prod/archive");
        let r = router(st.clone()).oneshot(request).await.unwrap();
        assert_eq!(r.status(), StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(300)).await;
        let task = find(&st, EXPORT_TASK).unwrap();
        assert!(task.active(), "{task:?}");
        let stop = sparkles_runtime::startup::StopFlag::unset();
        sparkles_runtime::startup::begin_shutdown(&st, &stop);
        assert_eq!(ended(&st, &task.id).await.state, "cancelled");
        // one error in place of the end, and then the end for a reader that goes on
        let items = r.into_body().into_data_stream().take(1000);
        let items = tokio::time::timeout(WAIT, items.collect::<Vec<_>>()).await;
        let items = items.expect("a body that ends");
        assert!(items.last().unwrap().is_err(), "the archive was still sent");
        assert_eq!(items.iter().filter(|item| item.is_err()).count(), 1);
    }
}

/// An archive small enough for one buffer keeps its task and its slot until it is
/// delivered, and ends with the task and at the deadline until then.
#[tokio::test]
async fn a_small_export_is_a_task_until_it_is_delivered() {
    let dir = tempfile::tempdir().unwrap();
    let st = source(dir.path(), DATA, |st| {
        st.exports.set_max(1);
        st.stream_idle_timeout = Duration::from_secs(600);
    });
    let app = router(st.clone());
    let open = |query: &'static str| {
        let request = empty_req("GET", &format!("/api/v1/datasets/prod/archive{query}"));
        let (app, st) = (app.clone(), st.clone());
        async move {
            let r = app.oneshot(request).await.unwrap();
            assert_eq!(r.status(), StatusCode::OK);
            (r.into_body(), find(&st, EXPORT_TASK).unwrap().id)
        }
    };
    let read = |body: Body| axum::body::to_bytes(body, usize::MAX);

    let (body, id) = open("").await;
    // long enough for a producer that does not wait for the reader to end the task
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(find(&st, EXPORT_TASK).unwrap().active());
    assert_eq!(st.exports.running(), 1);
    let r = get_uri(&app, "/api/v1/datasets/prod/archive").await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(r.json()["code"], "export-busy");
    let r = send(
        &app,
        empty_req("POST", &format!("/api/v1/server/tasks/{id}/cancel")),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(ended(&st, &id).await.state, "cancelled");
    assert!(read(body).await.is_err(), "the archive was still sent");
    eventually("a free export slot", || st.exports.running() == 0).await;

    let (body, id) = open("?timeout=2").await;
    assert_eq!(ended(&st, &id).await.state, "failed");
    assert!(read(body).await.is_err(), "sent after the deadline");
    eventually("a free export slot", || st.exports.running() == 0).await;

    let (body, id) = open("").await;
    let wire = read(body).await.unwrap();
    assert!(wire.len() < 1 << 20);
    let task = ended(&st, &id).await;
    assert_eq!(task.state, "done", "{task:?}");
    assert_eq!(task.detail.unwrap()["bytes"], wire.len() as u64);
    eventually("a free export slot", || st.exports.running() == 0).await;
}

#[tokio::test]
async fn a_source_that_goes_away_leaves_no_clone() {
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let a = source(a_dir.path(), &large(), |_| {});
    let reached = Arc::new(Notify::new());
    let direct = listen(router(a.clone())).await;
    let b = state(b_dir.path(), |_| {});
    let app = router(b.clone());

    // the connection breaks in the middle of the archive
    let addr = proxy(direct, 2 << 20, After::Cut, reached.clone()).await;
    let task = ended(&b, &remote_clone(&app, addr, "").await).await;
    assert_eq!(task.state, "failed", "{task:?}");
    nothing_left(&b);
    assert_eq!(export_ended(&a).await.state, "cancelled");

    // the source's operator cancels the export
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let after = After::Resume(release.clone());
    let addr = proxy(direct, 2 << 20, after, reached.clone()).await;
    let id = remote_clone(&app, addr, "").await;
    reached.notified().await;
    let export = find(&a, EXPORT_TASK).unwrap();
    assert!(matches!(a.cancel_task(&export.id), Some(Ok(_))));
    assert_eq!(ended(&a, &export.id).await.state, "cancelled");
    release.notify_one();
    let task = ended(&b, &id).await;
    assert_eq!(task.state, "failed", "{task:?}");
    nothing_left(&b);

    // nothing listens any more
    let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = l.local_addr().unwrap();
    drop(l);
    let task = ended(&b, &remote_clone(&app, addr, "").await).await;
    assert_eq!(task.state, "failed", "{task:?}");
    nothing_left(&b);
}

/// A damaged archive in a complete `200` response is refused by its digest, its counts or
/// its trailer.
#[tokio::test]
async fn damaged_remote_archives_are_refused() {
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let wire = archive(&source(a_dir.path(), DATA, |_| {}));
    let served = Arc::new(parking_lot::Mutex::new(Vec::new()));
    let body = served.clone();
    let fake = Router::new().route(
        "/api/v1/datasets/{ds}/archive",
        axum::routing::get(move || async move { body.lock().clone() }),
    );
    let addr = listen(fake).await;
    let b = state(b_dir.path(), |_| {});
    let app = router(b.clone());
    let flipped = |at: usize| {
        let mut wire = wire.clone();
        wire[at] ^= 1;
        wire
    };
    let mut trailing = wire.clone();
    trailing.push(0);
    for (what, bytes, expected) in [
        ("a digest", flipped(wire.len() - 1), "failed"),
        ("a count", flipped(wire.len() - 33), "failed"),
        ("a header", flipped(40), "failed"),
        ("a statement", flipped(wire.len() - 60), "failed"),
        ("half", wire[..wire.len() / 2].to_vec(), "failed"),
        ("a cut trailer", wire[..wire.len() - 1].to_vec(), "failed"),
        ("trailing bytes", trailing, "failed"),
        ("nothing", Vec::new(), "failed"),
        ("the archive", wire.clone(), "done"),
    ] {
        *served.lock() = bytes;
        let task = ended(&b, &remote_clone(&app, addr, "").await).await;
        assert_eq!(task.state, expected, "{what}: {task:?}");
        if expected == "failed" {
            nothing_left(&b);
        }
    }
    assert!(b.get("copy").is_some());
}

#[tokio::test]
async fn an_upload_can_be_cancelled_before_its_last_byte() {
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let wire = archive(&source(a_dir.path(), &literals(1100), |_| {}));
    let b = state(b_dir.path(), |_| {});
    let app = router(b.clone());
    let (sender, body) = open_upload(wire[..wire.len() - 1].to_vec());
    let request = tokio::spawn({
        let app = app.clone();
        async move { send(&app, upload(body)).await }
    });
    eventually("the clone task", || find(&b, "clone").is_some()).await;
    let task = find(&b, "clone").unwrap();
    assert!(task.active() && task.cancellable, "{task:?}");
    assert_eq!(task.target.as_deref(), Some("copy"));
    #[cfg(target_os = "linux")]
    let files = {
        eventually("the spooled upload", || !spooled().is_empty()).await;
        spooled()
    };
    let r = send(
        &app,
        empty_req("POST", &format!("/api/v1/server/tasks/{}/cancel", task.id)),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    // the client gets its answer although it never finished the upload
    let r = tokio::time::timeout(WAIT, request).await.unwrap().unwrap();
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{}", r.text());
    assert_eq!(r.json()["code"], "cancelled");
    assert!(sender.is_closed(), "the server reads the body no further");
    assert_eq!(ended(&b, &task.id).await.state, "cancelled");
    nothing_left(&b);
    #[cfg(target_os = "linux")]
    eventually("the spooled upload to go", || {
        files.iter().all(|f| !f.exists())
    })
    .await;

    let r = send(&app, upload(Body::from(wire))).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = ended(&b, r.json()["id"].as_str().unwrap()).await;
    assert_eq!(task.state, "done", "{task:?}");
}

/// An upload is received while its task waits for a slot, and either can end the other.
#[tokio::test]
async fn a_queued_upload_can_be_cancelled() {
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let wire = archive(&source(a_dir.path(), DATA, |_| {}));
    let b = state(b_dir.path(), |st| st.task_queue.set_kind_max("clone", 1));
    let gate = Arc::new(std::sync::Barrier::new(2));
    let held = gate.clone();
    let id = b.next_task_id();
    b.start_task_opts(id, "clone", "x", Some("y"), true, move |_| {
        held.wait();
        Ok("done".into())
    });
    let app = router(b.clone());
    let (_sender, body) = open_upload(wire[..100].to_vec());
    let request = tokio::spawn({
        let app = app.clone();
        async move { send(&app, upload(body)).await }
    });
    let queued = || find(&b, "clone").filter(|t| t.state == "queued");
    eventually("the queued clone", || queued().is_some()).await;
    assert!(matches!(b.cancel_task(&queued().unwrap().id), Some(Ok(_))));
    let r = tokio::time::timeout(WAIT, request).await.unwrap().unwrap();
    assert_eq!(r.json()["code"], "cancelled", "{}", r.text());
    nothing_left(&b);

    let r = send(&app, upload(Body::from(wire))).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    gate.wait();
    let task = ended(&b, r.json()["id"].as_str().unwrap()).await;
    assert_eq!(task.state, "done", "{task:?}");
}

/// An upload that fails while its task waits for a slot ends the task and releases the
/// name at once, since the task may not start for a long time.
#[tokio::test]
async fn a_failed_upload_leaves_the_queue_while_the_slot_is_taken() {
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let wire = archive(&source(a_dir.path(), DATA, |_| {}));
    let b = state(b_dir.path(), |st| {
        st.task_queue.set_kind_max("clone", 1);
        st.stream_idle_timeout = Duration::from_millis(500);
    });
    let gate = Arc::new(std::sync::Barrier::new(2));
    let held = gate.clone();
    let busy = b.start_task_opts(b.next_task_id(), "clone", "x", Some("y"), true, move |_| {
        held.wait();
        Ok("done".into())
    });
    let app = router(b.clone());
    let queued = || find(&b, "clone").filter(|t| t.state == "queued");
    let last = || find(&b, "clone").unwrap();
    let released = || {
        nothing_left(&b);
        assert_eq!(b.task_queue.counts(), (1, 0));
    };

    // the client disconnects, which drops the handler
    let (_sender, body) = open_upload(wire[..100].to_vec());
    let request = tokio::spawn({
        let app = app.clone();
        async move { send(&app, upload(body)).await }
    });
    eventually("the queued clone", || queued().is_some()).await;
    let id = queued().unwrap().id;
    request.abort();
    let task = ended(&b, &id).await;
    assert_eq!(task.state, "failed", "{task:?}");
    assert!(task.message.unwrap().contains("interrupted"));
    released();

    // the body fails
    let (sender, body) = open_upload(wire[..100].to_vec());
    let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
    sender.try_send(Err(reset)).unwrap();
    let r = send(&app, upload(body)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    assert_eq!(last().state, "failed");
    released();

    // the client stops sending
    let (_sender, body) = open_upload(wire[..100].to_vec());
    let r = send(&app, upload(body)).await;
    assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.text());
    assert_eq!(last().state, "failed");
    assert_eq!(last().message, Some(sparkles::Error::Timeout.to_string()));
    released();

    // a complete upload keeps its place in the queue
    let r = send(&app, upload(Body::from(wire))).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    assert_eq!(last().state, "queued");
    gate.wait();
    assert_eq!(ended(&b, &busy.id).await.state, "done");
    let task = ended(&b, &last().id).await;
    assert_eq!(task.state, "done", "{task:?}");
}

#[tokio::test]
async fn an_upload_that_breaks_off_releases_the_name() {
    let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let wire = archive(&source(a_dir.path(), DATA, |_| {}));
    let b = state(b_dir.path(), |st| {
        st.stream_idle_timeout = Duration::from_millis(500)
    });
    let app = router(b.clone());
    let last = || find(&b, "clone").unwrap();

    // the client disconnects, which drops the handler
    let (_sender, body) = open_upload(wire[..100].to_vec());
    let request = tokio::spawn({
        let app = app.clone();
        async move { send(&app, upload(body)).await }
    });
    eventually("the clone task", || find(&b, "clone").is_some()).await;
    request.abort();
    let task = ended(&b, &last().id).await;
    assert_eq!(task.state, "failed", "{task:?}");
    nothing_left(&b);

    // the body fails, and the name is free by the time of the answer
    let (sender, body) = open_upload(wire[..100].to_vec());
    let reset = std::io::Error::from(std::io::ErrorKind::ConnectionReset);
    sender.try_send(Err(reset)).unwrap();
    let r = send(&app, upload(body)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.text());
    nothing_left(&b);

    // the client stops sending
    let (_sender, body) = open_upload(wire[..100].to_vec());
    let r = send(&app, upload(body)).await;
    assert_eq!(r.status, StatusCode::REQUEST_TIMEOUT, "{}", r.text());
    nothing_left(&b);
    let task = ended(&b, &last().id).await;
    assert_eq!(task.message, Some(sparkles::Error::Timeout.to_string()));

    // a short upload that ends cleanly fails its import
    let r = send(&app, upload(Body::from(wire[..wire.len() - 1].to_vec()))).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    let task = ended(&b, r.json()["id"].as_str().unwrap()).await;
    assert_eq!(task.state, "failed", "{task:?}");
    nothing_left(&b);
}

#[cfg(feature = "auth")]
#[tokio::test]
async fn remote_clone_authorization_requires_federate_before_starting_a_task() {
    use crate::auth_test_support::{post_json_user, user_pw};

    let dir = tempfile::tempdir().unwrap();
    let origin = source(dir.path(), DATA, |_| {});
    let addr = listen(router(origin.clone())).await;
    let destination = super::auth::build_extra(format!(
        r#"
[[users]]
name = "cloner"
password = "{}"
datasets = {{ wiki = "admin", "wiki-*" = "admin" }}
server = ["federate"]
"#,
        user_pw("cloner"),
    ));
    let uri = "/api/v1/datasets/wiki/clone";
    let body = format!(r#"{{"name":"wiki-copy","remote":{{"url":"http://{addr}/prod"}}}}"#);
    // Carol has the same dataset grants as cloner, without the server permission.
    let denied = post_json_user(&destination.app, "carol", uri, &body).await;
    assert_eq!(denied.status, StatusCode::FORBIDDEN, "{}", denied.text());
    assert!(
        denied.json()["error"]
            .as_str()
            .unwrap()
            .contains("federate")
    );
    assert!(find(&destination.state, "clone").is_none());
    assert!(find(&origin, EXPORT_TASK).is_none());

    let accepted = post_json_user(&destination.app, "cloner", uri, &body).await;
    assert_eq!(accepted.status, StatusCode::ACCEPTED, "{}", accepted.text());
    let task = ended(&destination.state, accepted.json()["id"].as_str().unwrap()).await;
    assert_eq!(task.state, "done", "{task:?}");
    assert!(destination.state.get("wiki-copy").is_some());
}

/// The source decides who may export, and the destination sends only the credential that
/// its operator stored for that source.
#[cfg(feature = "auth")]
#[tokio::test]
async fn a_remote_clone_needs_the_sources_permission() {
    use crate::auth_test_support as auth;
    let token = auth::tok('c');
    let extra = format!(
        "[[tokens]]\nname = \"cloner\"\nhash = \"{}\"\ndatasets = {{ prod = \"admin\" }}\n\
         [[tokens]]\nname = \"reader\"\nhash = \"{}\"\ndatasets = {{ prod = \"read\" }}\n",
        sparkles_runtime::auth::token_hash(&token),
        sparkles_runtime::auth::token_hash(&auth::tok('r')),
    );
    let a = super::auth::build_extra(extra);
    let ds = a.state.create("prod", DbType::Persistent).unwrap();
    load_rdf(&ds.store, DATA, oxrdfio::RdfFormat::TriG);
    let addr = listen(a.app.clone()).await;
    let b_dir = tempfile::tempdir().unwrap();
    let b = state(b_dir.path(), |_| {});
    let app = router(b.clone());
    let keys = b_dir.path().join(".source-credentials");
    std::fs::create_dir_all(&keys).unwrap();
    for (name, token) in [
        ("cloner", token),
        ("reader", auth::tok('r')),
        ("revoked", auth::tok('z')),
    ] {
        let key = format!("archive:{name}\nhttp://{addr}/prod");
        let key = sparkles_runtime::resources::recipe::hash(key.as_bytes());
        std::fs::write(keys.join(format!("{key}.bearer")), token).unwrap();
    }
    for (credential, exports) in [
        (None, false),
        (Some("missing"), false),
        (Some("revoked"), false),
        (Some("reader"), false),
        (Some("cloner"), true),
    ] {
        let more = credential.map_or(String::new(), |c| format!(r#","credential":"{c}""#));
        let task = ended(&b, &remote_clone(&app, addr, &more).await).await;
        let expected = if exports { "done" } else { "failed" };
        assert_eq!(task.state, expected, "{credential:?}: {task:?}");
        assert_eq!(find(&a.state, EXPORT_TASK).is_some(), exports);
        if !exports {
            nothing_left(&b);
        }
    }
    let copy = b.get("copy").unwrap();
    assert_eq!(copy.store.forked_from().unwrap().id, ds.store.dataset_id());
}
