//! Exercise real workers at deterministic points where they still own staging files.

use super::*;
use std::path::Path;
use std::sync::mpsc;

const BACKUP: &str = "/$/backup/ds?compression=none";
const WAIT: Duration = Duration::from_secs(30);

/// Dropping the sender releases the worker, including on a test assertion failure.
fn pause(
    st: &AppState,
    point: &'static str,
) -> (tokio::sync::oneshot::Receiver<()>, mpsc::Sender<()>) {
    let (ready, reached) = tokio::sync::oneshot::channel();
    let (release, resume) = mpsc::channel();
    let gate = parking_lot::Mutex::new(Some((ready, resume)));
    st.get("ds").unwrap().store.set_failpoint(
        point,
        Some(Arc::new(move |_| {
            if let Some((ready, resume)) = gate.lock().take() {
                let _ = ready.send(());
                let _ = resume.recv_timeout(WAIT);
            }
        })),
    );
    (reached, release)
}

async fn start(app: &Router, uri: &str) -> String {
    let r = send(app, empty_req("POST", uri)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.text());
    format!("/api/v1/server/tasks/{}", r.json()["id"].as_str().unwrap())
}

async fn terminal(app: &Router, path: &str, state: &str) -> J {
    let task = tokio::time::timeout(WAIT, async {
        loop {
            let t = get_json(app, path).await;
            if !matches!(t["state"].as_str(), Some("running" | "queued")) {
                break t;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    })
    .await
    .expect("task did not end");
    assert_eq!(task["state"], state, "{task}");
    assert_eq!(task["success"], state == "done");
    assert_eq!(task["cancellable"], false);
    assert!(task["finishedAt"].is_string());
    assert_eq!(task["finished"], task["finishedAt"]);
    assert_eq!(
        send(app, empty_req("POST", &format!("{path}/cancel")))
            .await
            .status,
        StatusCode::CONFLICT
    );
    assert_eq!(get_json(app, path).await, task);
    task
}

fn files(dir: &Path) -> Vec<std::path::PathBuf> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect()
}

#[tokio::test]
async fn accepted_backup_cancellation_prevents_publication() {
    let s = server_with_type(DbType::Persistent);
    let dir = s.state.data_dir.join("backups");
    let (ready, release) = pause(&s.state, "http-backup-publish");
    let path = start(&s.app, BACKUP).await;
    tokio::time::timeout(WAIT, ready).await.unwrap().unwrap();
    assert_eq!(get_json(&s.app, &path).await["state"], "running");
    let staged = files(&dir);
    assert_eq!(staged.len(), 1);
    assert!(staged[0].metadata().unwrap().len() > 0);
    let cancel = send(&s.app, empty_req("POST", &format!("{path}/cancel"))).await;
    drop(release);
    assert_eq!(cancel.status, StatusCode::ACCEPTED);
    terminal(&s.app, &path, "cancelled").await;
    assert!(files(&dir).is_empty());

    terminal(&s.app, &start(&s.app, BACKUP).await, "done").await;
    let published = files(&dir);
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].extension().unwrap(), "nq");
}

#[tokio::test]
async fn restart_removes_an_interrupted_backup() {
    const CHILD: &str = "SPARKLES_TEST_INTERRUPTED_HTTP_BACKUP";
    if let Some(root) = std::env::var_os(CHILD) {
        let st = open_app_state(Path::new(&root), StoreOptions::default(), |_| {});
        let ds = st.create("ds", DbType::Persistent).unwrap();
        load_rdf(&ds.store, DATA, oxrdfio::RdfFormat::TriG);
        let app = router(st.clone());
        let (ready, _release) = pause(&st, "http-backup-publish");
        let path = start(&app, BACKUP).await;
        tokio::time::timeout(WAIT, ready).await.unwrap().unwrap();
        assert_eq!(get_json(&app, &path).await["state"], "running");
        // Exit without running the temp file, worker or catalog destructors.
        std::process::exit(73);
    }

    let root = tempfile::tempdir().unwrap();
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "router_tests::task_lifecycle::restart_removes_an_interrupted_backup",
        ])
        .env(CHILD, root.path())
        .env("TMPDIR", root.path())
        .status()
        .unwrap();
    assert_eq!(status.code(), Some(73));
    let dir = root.path().join("backups");
    let staged = files(&dir);
    assert_eq!(staged.len(), 1);
    assert!(staged[0].metadata().unwrap().len() > 0);
    for name in ["saved.nq", ".backup-manual"] {
        std::fs::write(dir.join(name), b"keep").unwrap();
    }

    let st = open_app_state(root.path(), StoreOptions::default(), |_| {});
    let app = router(st.clone());
    assert!(!staged[0].exists(), "abandoned backup {staged:?}");
    for name in ["saved.nq", ".backup-manual"] {
        assert_eq!(std::fs::read(dir.join(name)).unwrap(), b"keep");
    }
    assert_eq!(get_json(&app, "/$/tasks").await, serde_json::json!([]));
    load_rdf(
        &st.get("ds").unwrap().store,
        "<urn:new> <urn:p> 1 .",
        oxrdfio::RdfFormat::Turtle,
    );
    terminal(&app, &start(&app, BACKUP).await, "done").await;
}

#[test]
fn unknown_backup_owner_format_preserves_staging_and_refuses_new_dumps() {
    use sparkles_runtime::http::tasks_ctx::stage_backup;

    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("backups")).unwrap();
    let (_, stage) = stage_backup(root.path()).unwrap().keep().unwrap();
    let path = root.path().join("nq-backup-owner.json");
    let mut owner: J = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(owner["format"], 1);
    owner["format"] = 2.into();
    let newer = serde_json::to_vec(&owner).unwrap();
    std::fs::write(&path, &newer).unwrap();

    let st = open_app_state(root.path(), StoreOptions::default(), |_| {});
    assert!(stage.is_file());
    let error = stage_backup(&st.data_dir).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(std::fs::read(path).unwrap(), newer);
}

/// Reuse the same absolute path for two catalogs, as two containers mounting
/// independent data directories at /data would. Both see the same backup volume.
#[cfg(unix)]
#[tokio::test]
async fn backup_recovery_follows_the_catalog_across_mount_paths() {
    let root = tempfile::tempdir().unwrap();
    let volume = root.path().join("volume");
    let mount = root.path().join("data");
    let moved = root.path().join("moved");
    std::fs::create_dir(&volume).unwrap();
    let open = || {
        std::fs::create_dir(&mount).unwrap();
        std::os::unix::fs::symlink(&volume, mount.join("backups")).unwrap();
        open_app_state(&mount, StoreOptions::default(), |_| {})
    };

    let first = open();
    let tmp = sparkles_runtime::http::tasks_ctx::stage_backup(&first.data_dir).unwrap();
    let abandoned = volume.join(tmp.path().file_name().unwrap());
    drop(tmp.keep().unwrap());
    drop(first);
    std::fs::rename(&mount, &moved).unwrap();

    let second = open();
    assert!(
        abandoned.is_file(),
        "another catalog reclaimed the first dump"
    );
    second.create("ds", DbType::Persistent).unwrap();
    let app = router(second.clone());
    let (ready, release) = pause(&second, "http-backup-publish");
    let path = start(&app, BACKUP).await;
    tokio::time::timeout(WAIT, ready).await.unwrap().unwrap();
    let live = files(&volume)
        .into_iter()
        .find(|p| p != &abandoned)
        .unwrap();
    let owner = |dir: &Path| {
        let bytes = std::fs::read(dir.join("nq-backup-owner.json")).unwrap();
        let record: J = serde_json::from_slice(&bytes).unwrap();
        uuid::Uuid::parse_str(record["id"].as_str().unwrap()).unwrap()
    };
    assert_ne!(owner(&mount), owner(&moved));
    drop(open_app_state(&moved, StoreOptions::default(), |_| {}));
    assert!(
        !abandoned.exists(),
        "the original catalog lost its staging identity"
    );
    assert!(
        live.is_file(),
        "recovery removed the other catalog's live dump"
    );
    drop(release);
    terminal(&app, &path, "done").await;
    let published = files(&volume);
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].extension().unwrap(), "nq");
}

#[cfg(unix)]
#[tokio::test]
async fn copied_catalog_reclaims_only_abandoned_backups() {
    let s = server_with_type(DbType::Persistent);
    let root = &s.state.data_dir;
    let dir = root.join("backups");
    std::fs::create_dir_all(&dir).unwrap();
    let stale = sparkles_runtime::http::tasks_ctx::stage_backup(root).unwrap();
    let (_, abandoned) = stale.keep().unwrap();

    // A copy of the catalog retains its owner UUID but has its own catalog lock.
    let copy = tempfile::tempdir().unwrap();
    let owner = "nq-backup-owner.json";
    std::fs::copy(root.join(owner), copy.path().join(owner)).unwrap();
    std::os::unix::fs::symlink(&dir, copy.path().join("backups")).unwrap();
    let (ready, release) = pause(&s.state, "http-backup-publish");
    let path = start(&s.app, BACKUP).await;
    tokio::time::timeout(WAIT, ready).await.unwrap().unwrap();
    let live = files(&dir).into_iter().find(|p| p != &abandoned).unwrap();

    drop(open_app_state(copy.path(), StoreOptions::default(), |_| {}));
    assert!(!abandoned.exists());
    assert!(live.is_file(), "the copy reclaimed a live dump");
    drop(release);
    terminal(&s.app, &path, "done").await;
    let published = files(&dir);
    assert_eq!(published.len(), 1);
    assert_eq!(published[0].extension().unwrap(), "nq");
}

const CLONE: &str = "/api/v1/datasets/ds/clone?name=copy";
const COMPACT: &str = "/$/compact/ds";

#[tokio::test]
async fn cancel_a_built_compaction_and_withdraw_a_queued_clone() {
    let s = server_with_type(DbType::Persistent);
    s.state.task_queue.set_max(1);
    let ds = s.state.get("ds").unwrap();
    let (ready, release) = pause(&s.state, "compact-built");
    let compact = start(&s.app, COMPACT).await;
    tokio::time::timeout(WAIT, ready).await.unwrap().unwrap();
    let staged = files(ds.store.root().unwrap())
        .into_iter()
        .find(|dir| dir.join("compacting").is_file())
        .expect("unpublished generation");
    assert_eq!(get_json(&s.app, &compact).await["state"], "running");
    let queued = start(&s.app, CLONE).await;
    assert_eq!(get_json(&s.app, &queued).await["state"], "queued");
    assert_eq!(s.state.task_queue.counts(), (1, 1));
    assert_eq!(
        send(&s.app, empty_req("POST", CLONE)).await.status,
        StatusCode::CONFLICT
    );
    assert_eq!(
        send(&s.app, empty_req("POST", &format!("{queued}/cancel")))
            .await
            .status,
        StatusCode::ACCEPTED
    );
    let withdrawn = terminal(&s.app, &queued, "cancelled").await;
    assert_eq!(s.state.task_queue.counts(), (1, 0));
    assert!(s.state.get("copy").is_none());

    // Reusing the reservation must work even while the only worker is occupied.
    let retry = start(&s.app, CLONE).await;
    assert_ne!(retry, queued);
    let cancel = send(&s.app, empty_req("POST", &format!("{compact}/cancel"))).await;
    drop(release);
    assert_eq!(cancel.status, StatusCode::ACCEPTED);
    terminal(&s.app, &compact, "cancelled").await;
    assert!(!staged.exists());
    terminal(&s.app, &retry, "done").await;
    assert_eq!(get_json(&s.app, &queued).await, withdrawn);
    assert_eq!(
        s.state.get("copy").unwrap().store.snapshot().len(),
        ds.store.snapshot().len()
    );
    load_rdf(
        &ds.store,
        "<urn:new> <urn:p> 1 .",
        oxrdfio::RdfFormat::Turtle,
    );
    terminal(&s.app, &start(&s.app, COMPACT).await, "done").await;
    assert_eq!(s.state.task_queue.counts(), (0, 0));
}

#[tokio::test]
async fn cancelled_clone_discards_staging_and_releases_the_catalog() {
    let s = server_with_type(DbType::Persistent);
    // Copy a real control keyspace so the hook runs after the generation is written.
    let settings = r#"{"format":1,"profile":1,"enabled":true,"definitions":{}}"#;
    let result = send(
        &s.app,
        json_req("PUT", "/api/v1/datasets/ds/settings/jobs", settings),
    )
    .await;
    assert_eq!(result.status, StatusCode::OK, "{}", result.text());
    let (ready, release) = pause(&s.state, "clone-control-copied");
    let clone = start(&s.app, &format!("{CLONE}&jobs=copy")).await;
    tokio::time::timeout(WAIT, ready).await.unwrap().unwrap();
    let db = s.state.data_dir.join("databases");
    let staged = files(&db)
        .into_iter()
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".clone-")
        })
        .unwrap();
    assert!(staged.join("gen-0001").is_dir());
    assert_eq!(get_json(&s.app, &clone).await["state"], "running");
    let cancel = send(&s.app, empty_req("POST", &format!("{clone}/cancel"))).await;
    drop(release);
    assert_eq!(cancel.status, StatusCode::ACCEPTED);
    terminal(&s.app, &clone, "cancelled").await;
    assert!(!staged.exists() && !db.join("copy").exists());
    assert!(s.state.get("copy").is_none());
    terminal(&s.app, &start(&s.app, CLONE).await, "done").await;
    drop((s.app, s.state));
    let reopened = open_app_state(s._dir.path(), StoreOptions::default(), |_| {});
    let copy = reopened.get("copy").unwrap();
    load_rdf(
        &copy.store,
        "<urn:new> <urn:p> 1 .",
        oxrdfio::RdfFormat::Turtle,
    );
}

#[tokio::test]
async fn disconnect_cancels_a_listed_upload_and_releases_the_writer() {
    use sparkles_runtime::http::probe::{CURRENT, Gate, Probe, Release};

    let s = server_with_type(DbType::Persistent);
    let ds = s.state.get("ds").unwrap();
    let head = ds.store.head_commit().seq;
    let upload = || {
        req(
            "POST",
            "/ds/upload",
            Some("application/n-triples"),
            "<urn:new> <urn:p> <urn:o> .\n",
        )
    };
    // Let the worker enter the store. The probe only joins the blocking request
    // after disconnect, while the store failpoint stops it holding the writer.
    let gate = Arc::new(Gate::default());
    gate.release();
    let probe = Probe {
        blocking: Some(gate.clone()),
        ..Default::default()
    };
    let done = Release(gate);
    let (ready, release) = pause(&s.state, "before-publish-gate");
    let mut request = Box::pin(CURRENT.scope(probe, send(&s.app, upload())));
    tokio::select! {
        reached = ready => reached.unwrap(),
        r = &mut request => panic!("upload returned early: {}", r.text()),
        _ = tokio::time::sleep(WAIT) => panic!("upload did not reach publication"),
    }
    let try_writer = || {
        ds.store.try_write_with(
            sparkles::commit::CommitKind::Upload,
            sparkles::guard::WriteOptions {
                no_wait: true,
                ..Default::default()
            },
        )
    };
    assert!(matches!(try_writer(), Err(sparkles::Error::WriterBusy)));
    // Advance only the timer that lists long-running loads.
    tokio::time::pause();
    let start = std::time::Instant::now();
    while s.state.tasks.lock().is_empty() {
        assert!(start.elapsed() < WAIT, "upload was never listed");
        tokio::time::advance(Duration::from_secs(1)).await;
    }
    tokio::time::resume();
    let list = get_json(&s.app, "/$/tasks").await;
    assert_eq!(list[0]["kind"], "load");
    assert_eq!(list[0]["state"], "running");
    assert_eq!(list[0]["cancellable"], false);
    let path = format!("/api/v1/server/tasks/{}", list[0]["id"].as_str().unwrap());
    // Uploads are cancelled by dropping the request, not through the task cancellation endpoint.
    drop(request);
    drop(release);
    drop(done);
    drop(try_writer().expect("cancelled upload kept the writer lock"));
    terminal(&s.app, &path, "cancelled").await;
    assert_eq!(ds.store.head_commit().seq, head);
    let r = send(&s.app, upload()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text());
    assert_eq!(ds.store.head_commit().seq, head + 1);
}

#[tokio::test]
async fn withdrawing_an_unread_export_returns_its_only_slot() {
    let s = server_with_type(DbType::Persistent);
    s.state.exports.set_max(1);
    let export = || empty_req("GET", "/api/v1/datasets/ds/archive");
    let response = s.app.clone().oneshot(export()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let tasks = get_json(&s.app, "/$/tasks").await;
    assert_eq!(tasks[0]["kind"], "export");
    assert_eq!(tasks[0]["state"], "running");
    let path = format!("/api/v1/server/tasks/{}", tasks[0]["id"].as_str().unwrap());
    assert_eq!(
        send(&s.app, export()).await.status,
        StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        send(&s.app, empty_req("POST", &format!("{path}/cancel")))
            .await
            .status,
        StatusCode::ACCEPTED
    );
    terminal(&s.app, &path, "cancelled").await;
    assert!(
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .is_err()
    );
    let free = || async {
        tokio::time::timeout(WAIT, async {
            while s.state.exports.running() != 0 {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("export slot was not returned");
    };
    free().await;
    let retry = send(&s.app, export()).await;
    assert_eq!(retry.status, StatusCode::OK);
    assert!(!retry.body.is_empty());
    free().await;
}
