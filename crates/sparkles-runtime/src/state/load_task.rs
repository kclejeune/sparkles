//! Lists a load that a request waits for as a task, so that other requests can follow it.

use super::{AppState, Dataset, Task, TaskHandle, finish, now, task_state};
use parking_lot::Mutex;
use sparkles::task::{LoadObserver, LoadProgress};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// A load that ends sooner is never listed, so small writes do not push the finished
/// tasks out of the list.
const LIST_AFTER: Duration = Duration::from_secs(1);

/// The task kind of a load.
pub const LOAD_TASK: &str = "load";

/// The task of a load that runs inside its request, such as an upload. The load becomes a
/// `load` task once it has run for a second, and the task ends with the load. It cannot be
/// cancelled through the task list, since closing the request cancels it.
pub struct LoadTask(Arc<Inner>);

struct Inner {
    state: Arc<AppState>,
    dataset: String,
    dataset_id: uuid::Uuid,
    /// the branch loaded into, with its incarnation's id
    branch: (String, uuid::Uuid),
    request_id: Option<String>,
    started_at: String,
    /// set once the load is listed
    listed: Mutex<Option<TaskHandle>>,
}

impl LoadTask {
    /// The task of a load into `ds` for the request `request_id`, which the task's detail
    /// names, so that a client that chose the id can tell its own load from others.
    pub fn new(state: &Arc<AppState>, ds: &Dataset, request_id: Option<&str>) -> LoadTask {
        LoadTask(Arc::new(Inner {
            state: state.clone(),
            dataset: ds.name.clone(),
            dataset_id: ds.store.owner_dataset_id(),
            branch: (ds.branch_name(), ds.store.branch_id()),
            request_id: request_id.map(str::to_owned),
            started_at: now(),
            listed: Mutex::new(None),
        }))
    }

    /// Reports the progress of the load to the task.
    pub fn observer(&self) -> LoadObserver {
        let inner = self.0.clone();
        LoadObserver::new(move |p| inner.report(p))
    }

    /// Report `p` to the task, listing it first when the load has run long enough.
    pub fn report(&self, p: &LoadProgress) {
        self.0.report(p);
    }

    /// End the task with the number of quads read, or with the error. The error's text
    /// can quote the loaded data, so the task only says that the load failed.
    pub fn finish(self, result: Result<u64, &sparkles::Error>) {
        self.0.finish(match result {
            Ok(n) => Ok(format!("loaded {n} quads")),
            Err(sparkles::Error::Cancelled) => Err(sparkles::Error::Cancelled.into()),
            Err(_) => Err(anyhow::anyhow!("load failed")),
        });
    }
}

impl Drop for LoadTask {
    fn drop(&mut self) {
        // Nothing is listed any more after an explicit `finish`.
        self.0.finish(Err(anyhow::anyhow!("load failed")));
    }
}

impl Inner {
    fn report(&self, p: &LoadProgress) {
        let mut listed = self.listed.lock();
        if listed.is_none() {
            if p.elapsed < LIST_AFTER || p.phase == sparkles::task::LoadPhase::Done {
                return;
            }
            *listed = Some(self.list());
        }
        if let Some(task) = &*listed {
            task.load_progress(p, 0.0, 1.0);
        }
    }

    fn list(&self) -> TaskHandle {
        let cancel = Arc::new(AtomicBool::new(false));
        let id = self.state.next_task_id();
        self.state.push_task(Task {
            id: id.clone(),
            kind: LOAD_TASK.into(),
            dataset: self.dataset.clone(),
            target: None,
            state: task_state::RUNNING.into(),
            started_at: self.started_at.clone(),
            finished_at: None,
            message: None,
            progress: Some(0.0),
            phase: None,
            estimated_remaining_ms: None,
            cancellable: false,
            detail: self
                .request_id
                .as_ref()
                .map(|id| serde_json::json!({ "requestId": id })),
            cancel: cancel.clone(),
            branches: vec![self.branch.clone()],
            dataset_id: Some(self.dataset_id),
        });
        TaskHandle {
            state: self.state.clone(),
            id,
            cancel,
        }
    }

    fn finish(&self, result: anyhow::Result<String>) {
        if let Some(task) = self.listed.lock().take() {
            finish(&self.state.tasks, &task.id, result);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DbType;
    use sparkles::store::StoreOptions;
    use sparkles::task::LoadPhase;

    fn progress(phase: LoadPhase, fraction: f32, secs: u64, left: Option<u64>) -> LoadProgress {
        let mut p = LoadProgress::default();
        p.phase = phase;
        p.fraction = fraction;
        p.quads = 1_200_000;
        p.elapsed = Duration::from_secs(secs);
        p.estimated_remaining = left.map(Duration::from_millis);
        p
    }

    fn server() -> (tempfile::TempDir, Arc<AppState>, Arc<Dataset>) {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        let ds = state.attach("ds", DbType::Mem, None).unwrap();
        (dir, state, ds)
    }

    #[test]
    fn a_long_load_is_listed_with_its_estimate() {
        let (_dir, state, ds) = server();
        let task = LoadTask::new(&state, &ds, Some("r1"));
        task.report(&progress(LoadPhase::Parsing, 0.1, 0, None));
        assert!(state.tasks.lock().is_empty());

        task.report(&progress(LoadPhase::Indexing, 0.7, 5, Some(14_000)));
        let json = serde_json::to_value(&state.tasks.lock()[0]).unwrap();
        assert_eq!(json["kind"], "load");
        assert_eq!(json["dataset"], "ds");
        assert_eq!(json["state"], "running");
        assert_eq!(json["phase"], "indexing");
        assert_eq!(json["message"], "indexing · 1.2M quads");
        assert_eq!(json["estimatedRemainingMs"], 14_000);
        assert_eq!(json["detail"]["requestId"], "r1");
        assert_eq!(json["cancellable"], false);
        assert!((json["progress"].as_f64().unwrap() - 0.7).abs() < 1e-6);

        // An unknown remaining time is left out rather than sent as null or zero.
        task.report(&progress(LoadPhase::Writing, 0.95, 9, None));
        let json = serde_json::to_value(&state.tasks.lock()[0]).unwrap();
        assert_eq!(json["phase"], "writing");
        assert!(json.get("estimatedRemainingMs").is_none(), "{json}");

        task.report(&progress(LoadPhase::Writing, 0.96, 10, Some(500)));
        task.finish(Ok(3));
        let tasks = state.tasks.lock();
        assert_eq!(tasks.len(), 1);
        let json = serde_json::to_value(&tasks[0]).unwrap();
        assert_eq!(json["state"], "done");
        assert_eq!(json["message"], "loaded 3 quads");
        assert_eq!(json["progress"], 1.0);
        for gone in ["phase", "estimatedRemainingMs"] {
            assert!(json.get(gone).is_none(), "{json}");
        }
    }

    #[test]
    fn a_failed_load_does_not_quote_its_error() {
        let (_dir, state, ds) = server();
        for (error, end) in [
            (sparkles::Error::invalid("secret"), task_state::FAILED),
            (sparkles::Error::Cancelled, task_state::CANCELLED),
        ] {
            let task = LoadTask::new(&state, &ds, None);
            task.report(&progress(LoadPhase::Parsing, 0.1, 2, None));
            task.finish(Err(&error));
            let tasks = state.tasks.lock();
            let last = tasks.last().unwrap();
            assert_eq!(last.state, end);
            assert!(!last.message.as_deref().unwrap().contains("secret"));
            assert!(last.detail.is_none());
        }
        // A panic in the load drops the task.
        let task = LoadTask::new(&state, &ds, None);
        task.report(&progress(LoadPhase::Parsing, 0.1, 2, None));
        drop(task);
        assert_eq!(state.tasks.lock().last().unwrap().state, task_state::FAILED);
    }
}
