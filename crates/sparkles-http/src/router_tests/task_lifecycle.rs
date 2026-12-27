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
    format!("/$/tasks/{}", r.json()["id"].as_str().unwrap())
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
        send(app, empty_req("DELETE", path)).await.status,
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
    let cancel = send(&s.app, empty_req("DELETE", &path)).await;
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

    // A second catalog may use the same backup mount.
    #[cfg(unix)]
    {
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(&dir, other.path().join("backups")).unwrap();
        drop(open_app_state(
            other.path(),
            StoreOptions::default(),
            |_| {},
        ));
        assert!(staged[0].is_file());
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
