use super::*;
#[cfg(test)]
use std::time::Duration;

type Hook = Box<dyn FnOnce() + Send>;
type TaskHooks = Mutex<BTreeMap<String, Hook>>;
static TASK_RETIREMENT_HOOK: TaskHooks = Mutex::new(BTreeMap::new());
static TASK_START_HOOK: TaskHooks = Mutex::new(BTreeMap::new());

#[derive(Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
pub enum HookPoint {
    BeforeMutation,
    /// before the views maintained at commit are prepared for a dataset that opened
    PreparingViews,
    /// after the catalog published an attachment and before it is routed
    AttachmentPublished,
    #[cfg(feature = "otel")]
    RenamePublished,
    RenameCleanup,
    /// The scheduler of segment transfers looks at a dataset or branch.
    TieringPass,
    /// The scheduler has decided to start a transfer and has not started it.
    TieringAdmission,
    #[cfg(feature = "otel")]
    WaitingForRename,
    #[cfg(all(feature = "backup", feature = "otel"))]
    SwapReserved,
    #[cfg(all(feature = "backup", feature = "otel"))]
    SwapPending,
}

#[derive(Default)]
pub struct LifecycleHooks(Mutex<BTreeMap<(HookPoint, String), Hook>>);

impl LifecycleHooks {
    pub fn set(&self, point: HookPoint, name: &str, f: impl FnOnce() + Send + 'static) {
        self.0.lock().insert((point, name.into()), Box::new(f));
    }

    pub fn run(&self, point: HookPoint, name: &str) {
        let hook = self.0.lock().remove(&(point, name.into()));
        if let Some(f) = hook {
            f();
        }
    }
}

pub fn task_retirement_hook(kind: &str) {
    run_task_hook(&TASK_RETIREMENT_HOOK, kind);
}

pub fn task_start_hook(kind: &str) {
    run_task_hook(&TASK_START_HOOK, kind);
}

fn run_task_hook(hook: &TaskHooks, kind: &str) {
    let hook = hook.lock().remove(kind);
    if let Some(f) = hook {
        f();
    }
}

#[cfg(test)]
mod unit_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn server_namespaces_are_never_dataset_targets() {
        let dir = tempfile::tempdir().unwrap();
        let st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        st.create("source", DbType::Memory).unwrap();
        for name in ["api", "ui", "mcp", "ld", "ols4", "$", ".well-known"] {
            assert!(!valid_name(name));
            assert!(st.create(name, DbType::Memory).is_err());
            assert!(st.attach(name, DbType::Memory, None).is_err());
            assert!(st.rename("source", name).is_err());
            assert!(st.reserve(name, "clone").is_err());
            assert!(st.reserve_restore(name, "restore").is_err());
            assert!(st.get(name).is_none());
        }
        assert!(st.get("source").is_some());
        assert!(valid_name("api-data"));
    }

    #[test]
    fn a_task_names_its_phase_and_estimates_only_counted_work() {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        let listed = |h: &TaskHandle| {
            let tasks = h.state.tasks.lock();
            let task = tasks.iter().find(|t| t.id == h.id).unwrap();
            serde_json::to_value(task).unwrap()
        };
        let (done, wait) = mpsc::channel();
        st.start_task("progress", "", move |h| {
            let ctl = h.control();
            ctl.progress.report(0.2, "auto: planning");
            let planning = listed(h);
            let counted = |n| sparkles::task::counted("uploading", n, 4, "blobs");
            ctl.progress.report(0.2, &counted(0));
            std::thread::sleep(Duration::from_millis(1_100));
            ctl.progress.report(0.4, &counted(1));
            let uploading = listed(h);
            // a step without a count leaves nothing of the estimate
            h.progress(0.9, "checking");
            let checking = listed(h);
            h.measured(0.9, 0.0..1.0, "building");
            std::thread::sleep(Duration::from_millis(1_100));
            h.measured(0.95, 0.0..1.0, "building");
            done.send([planning, uploading, checking, listed(h)])
                .unwrap();
            Ok("backed up".into())
        });
        let [planning, uploading, checking, building] =
            wait.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(planning["phase"], "planning");
        assert_eq!(planning["message"], "auto: planning");
        assert!(planning.get("estimatedRemainingMs").is_none());
        assert_eq!(uploading["phase"], "uploading");
        assert_eq!(uploading["message"], "uploading · 1 of 4 blobs");
        // a quarter of the counted work took a little more than a second
        let left = uploading["estimatedRemainingMs"].as_u64().unwrap();
        assert!((3_000..60_000).contains(&left), "{left}");
        assert_eq!(checking["phase"], "checking");
        assert!(checking.get("estimatedRemainingMs").is_none());
        assert!(building["estimatedRemainingMs"].as_u64().unwrap() > 0);

        let end = Instant::now() + Duration::from_secs(30);
        while st.tasks.lock()[0].active() && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        let json = serde_json::to_value(&st.tasks.lock()[0]).unwrap();
        assert_eq!(json["state"], "done");
        for gone in ["phase", "estimatedRemainingMs"] {
            assert!(json.get(gone).is_none(), "{json}");
        }
    }

    #[test]
    fn finished_tasks_release_server_ownership_before_worker_retirement() {
        let dir = tempfile::tempdir().unwrap();
        for (kind, expected) in [
            ("retirement-success", task_state::DONE),
            ("retirement-error", task_state::FAILED),
            ("retirement-cancelled", task_state::CANCELLED),
            ("backup-retirement", task_state::DONE),
        ] {
            let st = Arc::new(
                AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30))
                    .unwrap(),
            );
            if kind == "retirement-success" {
                drop(st.create("prod", DbType::Persistent).unwrap());
            }
            let tasks = st.tasks.clone();
            let (retired, retired_rx) = mpsc::channel();
            let (release, release_rx) = mpsc::channel();
            TASK_RETIREMENT_HOOK.lock().insert(
                kind.to_string(),
                Box::new(move || {
                    retired.send(()).unwrap();
                    let _ = release_rx.recv_timeout(Duration::from_secs(30));
                }),
            );
            let task = st.start_task(kind, "", move |_| {
                match expected {
                    task_state::FAILED => anyhow::bail!("synthetic task failure"),
                    task_state::CANCELLED => return Err(sparkles::Error::Cancelled.into()),
                    _ => {}
                }
                Ok("completed".into())
            });
            retired_rx.recv_timeout(Duration::from_secs(30)).unwrap();
            let state = tasks
                .lock()
                .iter()
                .find(|t| t.id == task.id)
                .unwrap()
                .state
                .clone();
            assert_eq!(state, expected);
            let owners = Arc::strong_count(&st);
            drop(st);
            // Hold the retired worker open while proving the catalog is available.
            let reopened =
                AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30))
                    .expect("finished task must release the catalog before publishing completion");
            assert_eq!(
                owners, 1,
                "finished task must release every worker-owned server handle"
            );
            release.send(()).unwrap();
            drop(reopened);
        }
    }

    #[test]
    fn a_cancelled_start_drops_unrun_work_before_terminal_status() {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        st.task_queue.set_max(1);
        let (working, working_rx) = mpsc::channel();
        let (finish_first, finish_first_rx) = mpsc::channel();
        let first = st.start_task("retirement-blocker", "", move |_| {
            working.send(()).unwrap();
            finish_first_rx
                .recv_timeout(Duration::from_secs(30))
                .unwrap();
            Ok("done".into())
        });
        working_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let kind = "retirement-cancelled-start";
        let (starting, starting_rx) = mpsc::channel();
        let (start, start_rx) = mpsc::channel();
        TASK_START_HOOK.lock().insert(
            kind.to_string(),
            Box::new(move || {
                starting.send(()).unwrap();
                let _ = start_rx.recv_timeout(Duration::from_secs(30));
            }),
        );
        let (retired, retired_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel();
        TASK_RETIREMENT_HOOK.lock().insert(
            kind.to_string(),
            Box::new(move || {
                retired.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(30));
            }),
        );
        let captured = st.clone();
        let task = st.start_task_opts(st.next_task_id(), kind, "", None, true, move |_| {
            // The unrun closure retains a real catalog-owning server handle.
            drop(captured);
            panic!("cancelled queued work must not run");
        });
        assert_eq!(task.state, task_state::QUEUED);
        finish_first.send(()).unwrap();
        starting_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        while st
            .tasks
            .lock()
            .iter()
            .any(|t| t.id == first.id && t.active())
        {
            assert!(Instant::now() < deadline, "first task did not finish");
            std::thread::yield_now();
        }
        // The task left the queue, but its worker has not checked cancellation.
        st.cancel_task(&task.id).unwrap().unwrap();
        start.send(()).unwrap();
        retired_rx.recv_timeout(Duration::from_secs(30)).unwrap();
        assert_eq!(
            st.tasks
                .lock()
                .iter()
                .find(|t| t.id == task.id)
                .unwrap()
                .state,
            task_state::CANCELLED
        );
        assert_eq!(
            Arc::strong_count(&st),
            1,
            "cancelled unrun work must release its captured server handle"
        );
        drop(st);
        let reopened = AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30))
            .expect("cancelled unrun work must release its catalog before terminal status");
        release.send(()).unwrap();
        drop(reopened);
    }

    #[test]
    fn a_task_that_never_queues_starts_only_on_a_free_slot() {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        st.task_queue.set_max(1);
        let try_start = || st.try_start_task(st.next_task_id(), "try", "", |_| Ok("done".into()));
        let (finish_first, finish_first_rx) = mpsc::channel();
        let first = st.start_task("blocker", "", move |_| {
            finish_first_rx
                .recv_timeout(Duration::from_secs(30))
                .unwrap();
            Ok("done".into())
        });
        assert!(try_start().is_none());
        assert_eq!(st.tasks.lock().len(), 1, "a refused task is not listed");
        assert_eq!(st.task_queue.counts(), (1, 0));
        finish_first.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(30);
        let active = |id: &str| st.tasks.lock().iter().any(|t| t.id == id && t.active());
        while active(&first.id) {
            assert!(Instant::now() < deadline, "the first task did not finish");
            std::thread::yield_now();
        }
        let second = try_start().unwrap();
        assert_eq!(second.state, task_state::RUNNING);
        assert!(second.cancellable);
        while active(&second.id) {
            assert!(Instant::now() < deadline, "the second task did not finish");
            std::thread::yield_now();
        }
        st.stop_tasks();
        assert!(try_start().is_none());
        assert_eq!(st.tasks.lock().len(), 2);
    }

    #[test]
    fn exports_have_slots_of_their_own() {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        st.exports.set_max(2);
        let id = uuid::Uuid::new_v4();
        let start = || st.start_export("ds", id, ("main".into(), id));
        let (first, second) = (start().unwrap(), start().unwrap());
        assert_eq!(start().err(), Some(ExportRefused::Busy));
        assert_eq!(st.tasks.lock().len(), 2, "a refused export is not listed");
        assert_eq!(st.task_queue.counts(), (0, 0));
        second.finish(Ok(("sent".into(), serde_json::json!({ "bytes": 1 }))));
        assert_eq!(st.exports.running(), 1);
        let third = start().unwrap();
        st.stop_tasks();
        assert_eq!(start().err(), Some(ExportRefused::Draining));
        for export in [first, third] {
            assert!(export.cancel_flag().load(Ordering::Relaxed));
            drop(export);
        }
        assert_eq!(st.exports.running(), 0);
        let states: Vec<_> = st.tasks.lock().iter().map(|t| t.state.clone()).collect();
        assert_eq!(
            states,
            [
                task_state::CANCELLED,
                task_state::DONE,
                task_state::CANCELLED
            ]
        );
    }

    #[test]
    fn an_export_whose_cancellation_was_accepted_does_not_end_as_done() {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        let id = uuid::Uuid::new_v4();
        for cancelled in [false, true] {
            let export = st.start_export("ds", id, ("main".into(), id)).unwrap();
            let (task, done) = (export.id().to_owned(), export.done_flag());
            if cancelled {
                assert!(matches!(st.cancel_task(&task), Some(Ok(_))));
            }
            // the last byte was sent before the export saw the request
            export.finish(Ok(("sent".into(), serde_json::json!({ "bytes": 1 }))));
            assert_eq!(done.load(Ordering::Acquire), !cancelled);
            let tasks = st.tasks.lock();
            let ended = tasks.iter().find(|t| t.id == task).unwrap();
            let expected = if cancelled {
                task_state::CANCELLED
            } else {
                task_state::DONE
            };
            assert_eq!(ended.state, expected);
            assert_eq!(ended.detail.is_some(), !cancelled);
        }
    }

    #[test]
    fn delete_and_rename_wait_for_a_short_lived_holder() {
        let dir = tempfile::tempdir().unwrap();
        let st =
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap();
        for name in [
            "held-briefly",
            "renamed-briefly",
            "worker-held",
            "worker-renamed",
        ] {
            drop(st.create(name, DbType::Persistent).unwrap());
        }
        // A worker holds the dataset itself rather than the server's wrapper.
        for (name, rename) in [("worker-held", false), ("worker-renamed", true)] {
            let inner = st.catalog.get(name).unwrap();
            let holder = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                drop(inner);
            });
            if rename {
                st.rename(name, "worker-renamed-after").unwrap();
            } else {
                assert!(st.delete(name).unwrap());
            }
            holder.join().unwrap();
        }
        // Like the first round of a new dataset's view worker, a holder that lets go
        // within the drain window does not refuse the change.
        let brief = |ds: Arc<Dataset>| {
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(200));
                drop(ds);
            })
        };
        let holder = brief(st.get("held-briefly").unwrap());
        assert!(st.delete("held-briefly").unwrap());
        holder.join().unwrap();
        let holder = brief(st.get("renamed-briefly").unwrap());
        st.rename("renamed-briefly", "renamed-after").unwrap();
        holder.join().unwrap();
        assert!(st.get("renamed-after").is_some());
        // A memory dataset's handles do not block its rename, so it does not wait.
        drop(st.create("memory-held", DbType::Memory).unwrap());
        let kept = st.catalog.get("memory-held").unwrap();
        let started = Instant::now();
        st.rename("memory-held", "memory-renamed").unwrap();
        assert!(started.elapsed() < LEAVE_DRAIN, "{:?}", started.elapsed());
        drop(kept);
        // A holder that outlasts the window is still refused, and the dataset stays.
        let kept = st.get("renamed-after").unwrap();
        let started = Instant::now();
        let e = st.delete("renamed-after").unwrap_err().to_string();
        assert!(e.contains("still has live requests"), "{e}");
        assert!(started.elapsed() >= LEAVE_DRAIN);
        drop(kept);
        assert!(st.get("renamed-after").is_some());
    }

    #[test]
    fn a_slow_delete_does_not_block_lookups_of_other_datasets() {
        let dir = tempfile::tempdir().unwrap();
        let st = Arc::new(
            AppState::new(dir.path(), StoreOptions::default(), Duration::from_secs(30)).unwrap(),
        );
        let target = "slow-delete-target";
        drop(st.create(target, DbType::Persistent).unwrap());
        drop(st.create("bystander", DbType::Persistent).unwrap());
        let (entered, entered_rx) = mpsc::channel();
        let (release, release_rx) = mpsc::channel::<()>();
        st.lifecycle_hooks
            .set(HookPoint::BeforeMutation, target, move || {
                entered.send(()).unwrap();
                release_rx.recv().unwrap();
            });
        let deleter = {
            let st = st.clone();
            std::thread::spawn(move || st.delete(target).unwrap())
        };
        entered_rx.recv_timeout(Duration::from_secs(10)).unwrap();
        let (found, found_rx) = mpsc::channel();
        {
            let st = st.clone();
            std::thread::spawn(move || found.send(st.get("bystander").is_some()));
        }
        let lookup = found_rx.recv_timeout(Duration::from_secs(5));
        // the dataset being deleted is not found while the delete runs
        let gone = st.get(target).is_none();
        release.send(()).unwrap();
        assert!(deleter.join().unwrap());
        assert_eq!(lookup, Ok(true), "a lookup waited for the delete");
        assert!(gone);
        assert!(st.get(target).is_none());
        assert!(!dir.path().join("databases").join(target).exists());
    }

    #[test]
    fn direct_naming_flags_win_over_the_fuseki_config() {
        use DirectMode::{Read, ReadWrite};
        let v = |s: &[&str]| s.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let n = GspDirectNaming::layered(&v(&["ds=read-write"]), &v(&["ds=read"])).unwrap();
        assert_eq!(n.mode("ds"), Some(Read));
        let n = GspDirectNaming::layered(&v(&["ds=read"]), &v(&["ds=read-write"])).unwrap();
        assert_eq!(n.mode("ds"), Some(ReadWrite));
        // a bare flag covers the datasets no entry names
        let n = GspDirectNaming::layered(&v(&["ds=read"]), &v(&[""])).unwrap();
        assert_eq!(n.mode("ds"), Some(Read));
        assert_eq!(n.mode("other"), Some(ReadWrite));
        let n = GspDirectNaming::layered(&v(&["a=read"]), &v(&["b"])).unwrap();
        assert_eq!(
            (n.mode("a"), n.mode("b"), n.mode("c")),
            (Some(Read), Some(ReadWrite), None)
        );
    }
}

#[test]
fn app_state_defaults_follow_catalog_mode() {
    let dir = tempfile::tempdir().unwrap();
    let timeout = Duration::from_secs(17);
    let server = AppState::new(dir.path(), StoreOptions::default(), timeout).unwrap();
    let standalone = AppState::standalone(StoreOptions::default(), timeout);

    assert_eq!(server.data_dir, dir.path());
    assert_eq!(server.phase(), crate::obs::Phase::Starting);
    assert!(server.allow_service && server.access_log && server.metrics.enabled);
    assert!(standalone.data_dir.as_os_str().is_empty());
    assert_eq!(standalone.phase(), crate::obs::Phase::Ready);
    assert!(!standalone.allow_service && !standalone.access_log && !standalone.metrics.enabled);
    assert_eq!(server.default_timeout, timeout);
    assert_eq!(standalone.default_timeout, timeout);
}

#[test]
fn app_state_builder_injects_mcp_hooks_per_instance() {
    fn dummy_metrics(_: &AppState, out: &mut String) {
        out.push_str("# injected\n");
    }
    fn dummy_delete(_: &AppState, _: &str, _: Option<uuid::Uuid>) {}

    let dir = tempfile::tempdir().unwrap();
    let hooks_a = McpHooks {
        render_metrics: Some(dummy_metrics),
        ..Default::default()
    };
    let hooks_b = McpHooks {
        on_dataset_delete: Some(dummy_delete),
        ..Default::default()
    };

    let injected =
        AppStateBuilder::new(dir.path(), StoreOptions::default(), Duration::from_secs(30))
            .with_mcp_hooks(hooks_a)
            .with_mcp_hooks(hooks_b)
            .build()
            .unwrap();
    let bare = AppStateBuilder::standalone(StoreOptions::default(), Duration::from_secs(30))
        .build_standalone();

    assert!(injected.mcp_hooks().render_metrics.is_some());
    assert!(injected.mcp_hooks().on_dataset_delete.is_some());
    assert!(bare.mcp_hooks().render_metrics.is_none());
    assert!(bare.mcp_hooks().on_dataset_delete.is_none());

    let mut rendered = String::new();
    (injected.mcp_hooks().render_metrics.unwrap())(&injected, &mut rendered);
    assert_eq!(rendered, "# injected\n");

    let dir2 = tempfile::tempdir().unwrap();
    let (deferred, pending) = AppState::builder(
        dir2.path(),
        StoreOptions::default(),
        Duration::from_secs(30),
    )
    .with_mcp_hooks(hooks_a)
    .build_deferred()
    .unwrap();
    assert!(pending.is_empty());
    assert!(deferred.mcp_hooks().render_metrics.is_some());
    assert!(deferred.mcp_hooks().on_dataset_delete.is_none());
}

/// What the drain hook stops is refused before the server reports that it drains, so that
/// nothing is admitted in between.
#[cfg(test)]
#[test]
fn the_drain_hook_runs_before_the_server_reports_that_it_drains() {
    use crate::obs::Phase;
    thread_local! {
        static SEEN: std::cell::RefCell<Vec<Phase>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let hooks = McpHooks {
        on_drain: Some(|st| SEEN.with_borrow_mut(|s| s.push(st.phase()))),
        ..Default::default()
    };
    let st = AppStateBuilder::standalone(StoreOptions::default(), Duration::from_secs(30))
        .with_mcp_hooks(hooks)
        .build_standalone();
    let before = st.phase();
    assert_ne!(before, Phase::Draining);
    crate::startup::begin_shutdown(&st, &crate::startup::StopFlag::unset());
    assert_eq!(SEEN.take(), [before]);
    assert_eq!(st.phase(), Phase::Draining);
}

/// The failures of backup tasks name the task in the message and in the log, and keep the
/// id of a damaged blob.
#[cfg(all(test, feature = "backup"))]
#[test]
fn internal_backup_failures_name_their_task() {
    use sparkles_backup::{BackupError, Code};

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let marker = "/srv/marker-secret/repo";
    let failures = [
        (BackupError::internal(marker), "internal: ", ""),
        (
            BackupError::internal(marker).with("blob", "ab12"),
            "internal: ",
            "ab12",
        ),
        (
            BackupError::caused(Code::RestoreMismatch, "it does not open", marker),
            "restore-mismatch: ",
            "it does not open",
        ),
    ];
    for (failure, code, kept) in failures {
        let buf = Buf::default();
        let writer = buf.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let message = tracing::subscriber::with_default(subscriber, || {
            tracing::callsite::rebuild_interest_cache();
            failure_text("task-7", &crate::backup::ops::task_error(failure))
        });
        assert!(message.starts_with(code), "{message}");
        assert!(message.contains(kept), "{message}");
        assert!(message.ends_with("(task task-7)"), "{message}");
        assert!(!message.contains("marker-secret"), "{message}");
        let log = String::from_utf8(buf.0.lock().clone()).unwrap();
        assert!(log.contains(marker), "{log}");
        assert!(log.contains("task-7"), "{log}");
        assert_eq!(log.matches("ERROR").count(), 1, "{log}");
    }
    let busy = BackupError::new(Code::BackupBusy, "a restore of it runs");
    assert_eq!(
        failure_text("task-7", &crate::backup::ops::task_error(busy)),
        "backup-busy: a restore of it runs"
    );
}
