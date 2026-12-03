//! Detached-worker audit cancellation tests exercising `http::algo::probe`.
use super::*;

fn records(buf: &Buf) -> Vec<J> {
    String::from_utf8(buf.0.lock().clone())
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<J>(line).ok())
        .filter(|record| record["target"] == "sparkles::audit")
        .collect()
}

fn capture<T>(run: impl FnOnce() -> T) -> (T, Vec<J>) {
    let buf = Buf::default();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_current_span(true)
        .with_span_list(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(buf.clone())
        .finish();
    let result = tracing::subscriber::with_default(subscriber, || {
        tracing::callsite::rebuild_interest_cache();
        run()
    });
    (result, records(&buf))
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

#[derive(Clone, Copy, Debug)]
enum DetachedOperation {
    DatasetCreate,
    DatasetDelete,
    BranchCreate,
    BranchDelete,
}

fn cancellation_worker_case(operation: DetachedOperation, fail: bool, detach: bool) {
    use crate::http::algo::probe::{CURRENT, Gate, Probe, Release};

    let ((id, request_id), events) = capture(|| {
        runtime().block_on(async {
            let s = auth_server();
            let name = "audit-detached";
            let branch = "audit-detached-branch";
            if !matches!(operation, DetachedOperation::DatasetCreate) {
                s.state.create(name, DbType::Persistent).unwrap();
            }
            if matches!(operation, DetachedOperation::BranchDelete) {
                s.state
                    .get(name)
                    .unwrap()
                    .store
                    .create_branch(branch, &Default::default())
                    .unwrap();
            }
            let held = if fail && matches!(operation, DetachedOperation::DatasetDelete) {
                s.state.get(name)
            } else {
                None
            };
            let (method, uri, body) = match operation {
                DetachedOperation::DatasetCreate => (
                    "POST",
                    "/$/datasets".to_string(),
                    format!(r#"{{"dbName":"{name}","dbType":"persistent"}}"#),
                ),
                DetachedOperation::DatasetDelete => {
                    ("DELETE", format!("/$/datasets/{name}"), String::new())
                }
                DetachedOperation::BranchCreate => (
                    "POST",
                    format!("/$/branches/{name}"),
                    format!(r#"{{"name":"{branch}"}}"#),
                ),
                DetachedOperation::BranchDelete => (
                    "DELETE",
                    format!("/$/branches/{name}/{branch}"),
                    String::new(),
                ),
            };
            let request_id = format!("audit-{operation:?}-fail-{fail}-detach-{detach}");
            let gate = Arc::new(Gate::default());
            let probe = Probe {
                blocking: Some(gate.clone()),
                ..Default::default()
            };
            let app = s.app.clone();
            let rid = request_id.clone();
            let request = tokio::spawn(CURRENT.scope(probe, async move {
                call(
                    &app,
                    method,
                    &uri,
                    &[
                        ("authorization", &b("alice")),
                        ("content-type", "application/json"),
                        ("x-request-id", &rid),
                    ],
                    &body,
                )
                .await
            }));
            tokio::time::timeout(Duration::from_secs(10), gate.entered.notified())
                .await
                .expect("lifecycle mutation never entered its real blocking worker");
            let release = Release(gate.clone());
            let identity = s.state.get(name).map(|ds| ds.store.dataset_id());
            if fail {
                match operation {
                    DetachedOperation::DatasetCreate => {
                        s.state.create(name, DbType::Persistent).unwrap();
                    }
                    DetachedOperation::DatasetDelete => {}
                    DetachedOperation::BranchCreate => {
                        s.state
                            .get(name)
                            .unwrap()
                            .store
                            .create_branch(branch, &Default::default())
                            .unwrap();
                    }
                    DetachedOperation::BranchDelete => {
                        s.state
                            .get(name)
                            .unwrap()
                            .store
                            .delete_branch(branch, false)
                            .unwrap();
                    }
                }
            }
            let request = if detach {
                request.abort();
                assert!(matches!(request.await, Err(error) if error.is_cancelled()));
                None
            } else {
                Some(request)
            };
            gate.release();
            tokio::time::timeout(Duration::from_secs(10), gate.done.notified())
                .await
                .expect("actual lifecycle worker did not finish after release");
            assert!(!gate.timed_out.load(Ordering::Relaxed));
            if let Some(request) = request {
                let response = request.await.unwrap();
                if fail {
                    assert!(
                        response.status.is_client_error() || response.status.is_server_error(),
                        "worker failure returned success: {}",
                        response.text()
                    );
                } else {
                    assert!(response.status.is_success(), "{}", response.text());
                }
            }
            match operation {
                DetachedOperation::DatasetCreate => assert!(s.state.get(name).is_some()),
                DetachedOperation::DatasetDelete => {
                    assert_eq!(s.state.get(name).is_some(), fail);
                    if fail {
                        assert_eq!(
                            s.state.get(name).unwrap().store.dataset_id(),
                            identity.unwrap()
                        );
                    }
                }
                DetachedOperation::BranchCreate => {
                    assert!(s.state.get(name).unwrap().store.branch_info(branch).is_ok());
                }
                DetachedOperation::BranchDelete => {
                    assert!(
                        s.state
                            .get(name)
                            .unwrap()
                            .store
                            .branch_info(branch)
                            .is_err()
                    );
                }
            }
            let id = identity.or_else(|| s.state.get(name).map(|ds| ds.store.dataset_id()));
            drop(held);
            drop(release);
            (id.unwrap().to_string(), request_id)
        })
    });
    assert_eq!(
        events.len(),
        1,
        "cancellation worker terminal event missing or duplicated for {request_id}: {events:?}"
    );
    let fields = &events[0]["fields"];
    let operation = match operation {
        DetachedOperation::DatasetCreate => "dataset_created",
        DetachedOperation::DatasetDelete => "dataset_deleted",
        DetachedOperation::BranchCreate => "branch_created",
        DetachedOperation::BranchDelete => "branch_deleted",
    };
    assert_eq!(fields["principal"], "user:alice");
    assert_eq!(fields["dataset"], "audit-detached");
    assert_eq!(events[0]["span"]["request_id"], request_id);
    if fail {
        assert_eq!(fields["event"], "dataset_admin_failed");
        assert_eq!(fields["operation"], operation);
        assert!(fields["code"].as_str().is_some_and(|code| !code.is_empty()));
        assert!(fields.get("error").is_none());
    } else {
        assert_eq!(fields["event"], operation);
        assert_eq!(fields["id"], id);
    }
    if operation.starts_with("branch_") {
        assert_eq!(fields["branch"], "audit-detached-branch");
    }
}

#[test]
fn item62_audit_cancellation_attached_worker_controls() {
    for operation in [
        DetachedOperation::DatasetCreate,
        DetachedOperation::DatasetDelete,
        DetachedOperation::BranchCreate,
        DetachedOperation::BranchDelete,
    ] {
        for fail in [false, true] {
            cancellation_worker_case(operation, fail, false);
        }
    }
}

#[test]
fn item62_audit_cancellation_dataset_create_success() {
    cancellation_worker_case(DetachedOperation::DatasetCreate, false, true);
}

#[test]
fn item62_audit_cancellation_dataset_create_failure() {
    cancellation_worker_case(DetachedOperation::DatasetCreate, true, true);
}

#[test]
fn item62_audit_cancellation_dataset_delete_success() {
    cancellation_worker_case(DetachedOperation::DatasetDelete, false, true);
}

#[test]
fn item62_audit_cancellation_dataset_delete_failure() {
    cancellation_worker_case(DetachedOperation::DatasetDelete, true, true);
}

#[test]
fn item62_audit_cancellation_branch_create_success() {
    cancellation_worker_case(DetachedOperation::BranchCreate, false, true);
}

#[test]
fn item62_audit_cancellation_branch_create_failure() {
    cancellation_worker_case(DetachedOperation::BranchCreate, true, true);
}

#[test]
fn item62_audit_cancellation_branch_delete_success() {
    cancellation_worker_case(DetachedOperation::BranchDelete, false, true);
}

#[test]
fn item62_audit_cancellation_branch_delete_failure() {
    cancellation_worker_case(DetachedOperation::BranchDelete, true, true);
}
