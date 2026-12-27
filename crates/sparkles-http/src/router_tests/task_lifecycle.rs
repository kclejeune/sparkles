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
