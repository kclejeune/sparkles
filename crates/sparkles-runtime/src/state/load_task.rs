//! Lists a load that a request waits for as a task, so that other requests can follow it.

use super::{AppState, Dataset, Task, TaskFailure, TaskHandle, finish, now, task_state};
use parking_lot::Mutex;
use sparkles::task::{LoadFileState, LoadObserver, LoadProgress, display_name};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Weak};
use std::time::Duration;

/// A load that ends sooner is never listed, so small writes do not push the finished
/// tasks out of the list.
const LIST_AFTER: Duration = Duration::from_secs(1);

/// The files that a task's detail lists. Clients poll the task list, and the finished
/// tasks in it keep their detail, so a load of thousands of files is not listed whole.
const FILES_LISTED: usize = 100;

/// The task kind of a load.
pub const LOAD_TASK: &str = "load";

/// The task of a load that runs inside its request, such as an upload. The load becomes a
/// `load` task once a second has passed, whether or not it has reported anything, since it
/// can wait for the writer that long. The task ends with the load. It cannot be cancelled
/// through the task list, since closing the request cancels it.
pub struct LoadTask {
    inner: Arc<Inner>,
    /// lists the load when it falls due
    timer: Option<tokio::task::AbortHandle>,
}

struct Inner {
    state: Arc<AppState>,
    dataset: String,
    dataset_id: uuid::Uuid,
    /// the branch loaded into, with its incarnation's id
    branch: (String, uuid::Uuid),
    request_id: Option<String>,
    started_at: String,
    entry: Mutex<Entry>,
}

/// Where the load is in the task list.
enum Entry {
    /// not listed yet, with its last report
    Pending(Option<LoadProgress>),
    Listed(TaskHandle),
    /// the load has ended, so it is not listed any more
    Ended,
}

impl LoadTask {
    /// The task of a load into `ds` for the request `request_id`, which the task's detail
    /// names, so that a client that chose the id can tell its own load from others.
    /// Outside a Tokio runtime there is no timer, and only a report lists the load.
    pub fn new(state: &Arc<AppState>, ds: &Dataset, request_id: Option<&str>) -> LoadTask {
        let inner = Arc::new(Inner {
            state: state.clone(),
            dataset: ds.name.clone(),
            dataset_id: ds.store.owner_dataset_id(),
            branch: (ds.branch_name(), ds.store.branch_id()),
            request_id: request_id.map(str::to_owned),
            started_at: now(),
            entry: Mutex::new(Entry::Pending(None)),
        });
        let timer = tokio::runtime::Handle::try_current().ok().map(|runtime| {
            let due: Weak<Inner> = Arc::downgrade(&inner);
            let list = async move {
                tokio::time::sleep(LIST_AFTER).await;
                if let Some(inner) = due.upgrade() {
                    inner.due();
                }
            };
            runtime.spawn(list).abort_handle()
        });
        LoadTask { inner, timer }
    }

    /// Reports the progress of the load to the task.
    pub fn observer(&self) -> LoadObserver {
        let inner = self.inner.clone();
        LoadObserver::new(move |p| inner.report(p))
    }

    /// Report `p` to the task, listing it first when the load has run long enough.
    pub fn report(&self, p: &LoadProgress) {
        self.inner.report(p);
    }

    /// End the task with the number of quads read, or with the error. The error's text
    /// can quote the loaded data, so the task only says that the load failed.
    pub fn finish(self, result: Result<u64, &sparkles::Error>) {
        self.inner.finish(match result {
            Ok(n) => Ok(format!("loaded {n} quads")),
            Err(sparkles::Error::Cancelled) => Err(sparkles::Error::Cancelled.into()),
            Err(_) => Err(TaskFailure::error("load failed")),
        });
    }
}

impl Drop for LoadTask {
    fn drop(&mut self) {
        if let Some(timer) = &self.timer {
            timer.abort();
        }
        // This does nothing after an explicit `finish`.
        self.inner.finish(Err(TaskFailure::error("load failed")));
    }
}

impl Inner {
    fn report(&self, p: &LoadProgress) {
        let mut entry = self.entry.lock();
        if let Entry::Pending(last) = &mut *entry {
            if p.elapsed < LIST_AFTER || p.phase == sparkles::task::LoadPhase::Done {
                *last = Some(p.clone());
                return;
            }
            *entry = Entry::Listed(self.list());
        }
        if let Entry::Listed(task) = &*entry {
            self.show(task, p);
        }
    }

    fn show(&self, task: &TaskHandle, p: &LoadProgress) {
        task.load_progress(p, 0.0, 1.0);
        if !p.files.is_empty() {
            let mut detail = self.detail();
            describe_files(&mut detail, p);
            task.set_detail(detail);
        }
    }

    /// The load has run for long enough to be listed.
    fn due(&self) {
        let mut entry = self.entry.lock();
        if let Entry::Pending(last) = &mut *entry {
            let last = last.take();
            let task = self.list();
            if let Some(p) = &last {
                self.show(&task, p);
            }
            *entry = Entry::Listed(task);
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
            detail: Some(self.detail()),
            cancel: cancel.clone(),
            branches: vec![self.branch.clone()],
            dataset_id: Some(self.dataset_id),
            branch_epoch: None,
            starter: None,
        });
        TaskHandle {
            state: self.state.clone(),
            id,
            cancel,
        }
    }

    /// The branch is named here because `dataset` leaves it out.
    fn detail(&self) -> serde_json::Value {
        let (branch, branch_id) = &self.branch;
        let mut detail = serde_json::json!({ "branch": branch, "branchId": branch_id });
        if let Some(id) = &self.request_id {
            detail["requestId"] = id.as_str().into();
        }
        detail
    }

    fn finish(&self, result: anyhow::Result<String>) {
        let entry = std::mem::replace(&mut *self.entry.lock(), Entry::Ended);
        if let Entry::Listed(task) = entry {
            // A load that failed or was cancelled can leave an estimate behind.
            task.update(|t| {
                let files = t.detail.as_mut().and_then(|d| d.get_mut("files"));
                for file in files.and_then(|f| f.as_array_mut()).into_iter().flatten() {
                    if let Some(file) = file.as_object_mut() {
                        file.remove("estimatedRemainingMs");
                    }
                }
            });
            finish(&self.state.tasks, &task.id, result);
        }
    }
}

/// Add the files of the load at `p` to its task's `detail`. A name is cut to its last
/// component and made safe to show, since it can be a server path or a client's own text.
fn describe_files(detail: &mut serde_json::Value, p: &LoadProgress) {
    let files: Vec<_> = p
        .shown_files(FILES_LISTED)
        .into_iter()
        .map(|f| {
            let mut file = serde_json::json!({
                "name": display_name(&f.name),
                "state": f.state.as_str(),
                "bytes": f.bytes,
                "quads": f.quads,
            });
            if let Some(total) = f.total_bytes {
                file["totalBytes"] = total.into();
            }
            if let Some(ms) = f.estimated_remaining_ms() {
                file["estimatedRemainingMs"] = ms.into();
            }
            file
        })
        .collect();
    detail["files"] = files.into();
    detail["fileCount"] = p.files.len().into();
    detail["filesDone"] = p.count_files(LoadFileState::Done).into();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::DbType;
    use sparkles::store::StoreOptions;
    use sparkles::task::{LoadFile, LoadPhase};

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
        assert_eq!(json["detail"]["branch"], "main");
        assert_eq!(json["detail"]["branchId"], ds.store.branch_id().to_string());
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

    fn file(name: &str, state: LoadFileState, bytes: u64, left: Option<u64>) -> LoadFile {
        let mut f = LoadFile::default();
        f.name = name.into();
        f.state = state;
        f.bytes = bytes;
        f.total_bytes = Some(100);
        f.quads = bytes / 10;
        f.estimated_remaining = left.map(Duration::from_millis);
        f
    }

    #[test]
    fn a_load_lists_its_files() {
        let (_dir, state, ds) = server();
        let task = LoadTask::new(&state, &ds, Some("r1"));
        let detail = || state.tasks.lock()[0].detail.clone().unwrap();
        // A load without files, such as a generated one, has no members for them.
        task.report(&progress(LoadPhase::Parsing, 0.1, 2, None));
        assert!(detail().get("files").is_none());

        let mut p = progress(LoadPhase::Parsing, 0.2, 3, Some(9000));
        p.files = vec![
            file(
                "/tmp/sparkles-upload-1/a.ttl",
                LoadFileState::Done,
                100,
                None,
            ),
            file("b.nt.gz", LoadFileState::Parsing, 40, Some(6000)),
            file("c.nt", LoadFileState::Pending, 0, None),
        ];
        p.files[2].total_bytes = None;
        task.report(&p);
        let shown = detail();
        assert_eq!(shown["requestId"], "r1");
        assert_eq!(shown["branch"], "main");
        assert_eq!(shown["fileCount"], 3);
        assert_eq!(shown["filesDone"], 1);
        assert_eq!(
            shown["files"],
            serde_json::json!([
                { "name": "a.ttl", "state": "done", "bytes": 100, "totalBytes": 100, "quads": 10 },
                { "name": "b.nt.gz", "state": "parsing", "bytes": 40, "totalBytes": 100,
                  "quads": 4, "estimatedRemainingMs": 6000 },
                { "name": "c.nt", "state": "pending", "bytes": 0, "quads": 0 },
            ])
        );
        // The message goes to every list of tasks and still names no file.
        assert!(
            !state.tasks.lock()[0]
                .message
                .as_deref()
                .unwrap()
                .contains("b.nt")
        );

        // A cancelled load keeps the files as they were, without a prediction.
        task.finish(Err(&sparkles::Error::Cancelled));
        assert_eq!(detail()["files"][1]["state"], "parsing");
        assert!(detail()["files"][1].get("estimatedRemainingMs").is_none());
    }

    #[test]
    fn the_name_of_a_file_is_safe_to_show() {
        let (_dir, state, ds) = server();
        let task = LoadTask::new(&state, &ds, None);
        let mut p = progress(LoadPhase::Parsing, 0.2, 3, None);
        p.files = [r"C:\Users\ann\a.ttl", "b\u{202e}\x1b[2J.nt", "/", "/tmp/x/"]
            .map(|name| file(name, LoadFileState::Pending, 0, None))
            .into();
        task.report(&p);
        let detail = state.tasks.lock()[0].detail.clone().unwrap();
        let files = detail["files"].as_array().unwrap();
        let names: Vec<_> = files.iter().map(|f| f["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["a.ttl", "b??[2J.nt", "unnamed", "x"]);
    }

    #[test]
    fn a_long_list_of_files_is_cut_but_counted() {
        let (_dir, state, ds) = server();
        let task = LoadTask::new(&state, &ds, None);
        let mut p = progress(LoadPhase::Parsing, 0.9, 3, None);
        p.files = vec![file("done.nt", LoadFileState::Done, 100, None); 250];
        p.files[240] = file("now.nt", LoadFileState::Parsing, 50, None);
        task.report(&p);
        let detail = state.tasks.lock()[0].detail.clone().unwrap();
        let files = detail["files"].as_array().unwrap();
        assert_eq!(files.len(), FILES_LISTED);
        assert!(files.iter().any(|f| f["name"] == "now.nt"));
        assert_eq!(detail["fileCount"], 250);
        assert_eq!(detail["filesDone"], 249);
    }

    #[tokio::test]
    async fn a_load_that_reports_nothing_is_listed_until_it_ends() {
        let (_dir, state, ds) = server();
        let short = LoadTask::new(&state, &ds, Some("short"));
        let dropped = LoadTask::new(&state, &ds, Some("dropped"));
        let waiting = LoadTask::new(&state, &ds, Some("waiting"));
        waiting.report(&progress(LoadPhase::Parsing, 0.0, 0, None));
        let late = waiting.observer();
        short.finish(Ok(1));
        drop(dropped);
        tokio::time::sleep(LIST_AFTER + Duration::from_millis(300)).await;
        {
            let tasks = state.tasks.lock();
            assert_eq!(tasks.len(), 1);
            assert_eq!(tasks[0].state, task_state::RUNNING);
            assert_eq!(tasks[0].phase.as_deref(), Some("parsing"));
            assert_eq!(tasks[0].detail.as_ref().unwrap()["requestId"], "waiting");
        }
        waiting.finish(Ok(2));
        drop(late);
        let tasks = state.tasks.lock();
        assert_eq!(tasks.len(), 1);
        assert_eq!(tasks[0].state, task_state::DONE);
    }

    #[test]
    fn a_load_that_has_ended_is_not_listed_by_a_late_timer_or_report() {
        let (_dir, state, ds) = server();
        let task = LoadTask::new(&state, &ds, None);
        let inner = task.inner.clone();
        task.finish(Ok(0));
        inner.due();
        inner.report(&progress(LoadPhase::Writing, 0.9, 5, None));
        assert!(state.tasks.lock().is_empty());
    }

    #[test]
    fn a_failed_load_does_not_quote_its_error() {
        let (_dir, state, ds) = server();
        for (error, end, message) in [
            (
                sparkles::Error::invalid("secret"),
                task_state::FAILED,
                "load failed",
            ),
            (
                sparkles::Error::Corrupt("secret".into()),
                task_state::FAILED,
                "load failed",
            ),
            (
                sparkles::Error::Cancelled,
                task_state::CANCELLED,
                "cancelled",
            ),
        ] {
            let task = LoadTask::new(&state, &ds, None);
            task.report(&progress(LoadPhase::Parsing, 0.1, 2, None));
            task.finish(Err(&error));
            let tasks = state.tasks.lock();
            let last = tasks.last().unwrap();
            assert_eq!(last.state, end);
            assert_eq!(last.message.as_deref(), Some(message));
            assert!(last.detail.as_ref().unwrap().get("requestId").is_none());
        }
        // A panic in the load drops the task.
        let task = LoadTask::new(&state, &ds, None);
        task.report(&progress(LoadPhase::Parsing, 0.1, 2, None));
        drop(task);
        let tasks = state.tasks.lock();
        let last = tasks.last().unwrap();
        assert_eq!(last.state, task_state::FAILED);
        assert_eq!(last.message.as_deref(), Some("load failed"));
    }
}
