//! The lazy default pool is shared across datasets. A server with a specific
//! thread count passes the same handle to each runtime through RuntimeOptions.
use super::*;
use std::{cell::Cell as Local, num::NonZeroUsize, sync::OnceLock};

#[derive(Clone, Debug)]
pub struct ViewPool {
    threads: NonZeroUsize,
    pool: Arc<OnceLock<Option<rayon::ThreadPool>>>,
    dispatch: Arc<Mutex<()>>,
}

impl Default for ViewPool {
    fn default() -> Self {
        static DEFAULT: OnceLock<ViewPool> = OnceLock::new();
        DEFAULT
            .get_or_init(|| {
                Self::new(std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN))
            })
            .clone()
    }
}

impl ViewPool {
    pub fn new(threads: NonZeroUsize) -> Self {
        Self {
            threads,
            pool: Arc::default(),
            dispatch: Arc::default(),
        }
    }

    pub(super) fn get(&self) -> Option<&rayon::ThreadPool> {
        self.pool
            .get_or_init(|| {
                rayon::ThreadPoolBuilder::new()
                    .num_threads(self.threads.get())
                    .thread_name(|i| format!("sparkles-view-pass-{i}"))
                    .start_handler(|_| sparkles_core::threads::started())
                    .build()
                    .map_err(|e| tracing::warn!("running view passes serially: {e}"))
                    .ok()
            })
            .as_ref()
    }

    // Only inner work (such as masking permutations and join partitions)
    // may be stolen. A worker waiting inside a policy lock cannot safely
    // execute another cell, even from a different dataset sharing the pool.
    pub(super) fn dispatch<T: Send + Sync>(
        &self,
        pool: &rayon::ThreadPool,
        runtime: &Runtime,
        cells: &[Arc<Cell>],
        run: impl Fn(&Arc<Cell>) -> T + Sync,
    ) -> Vec<T> {
        let cleanup = Cleanup::default();
        let next = AtomicUsize::new(0);
        let results: Vec<_> = cells.iter().map(|_| OnceLock::new()).collect();
        {
            let _dispatch = self.dispatch.lock();
            // Every worker must enter its broadcast job before any inner
            // work is available to steal.
            let start = std::sync::Barrier::new(pool.current_num_threads());
            pool.broadcast(|_| {
                start.wait();
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(cell) = cells.get(i) else { break };
                    let value = runtime.in_pass(&cleanup, || run(cell));
                    let _ = results[i].set(value);
                }
            });
        }
        results
            .into_iter()
            .map(|slot| slot.into_inner().expect("worker completed"))
            .collect()
    }
}

type Pending = Arc<Mutex<Vec<Box<dyn FnOnce() + Send>>>>;

#[derive(Default)]
struct Cleanup(Pending);

impl Drop for Cleanup {
    fn drop(&mut self) {
        // The coordinator drains these only after releasing the pool AND its
        // worker gate. A callback can close another runtime waiting for either.
        for close in std::mem::take(&mut *self.0.lock()) {
            Operation::after(close);
        }
    }
}

thread_local! {
    static PENDING: Local<Option<Pending>> = const { Local::new(None) };
    static ACTIVE: Local<*const Runtime> = const { Local::new(std::ptr::null()) };
}

impl Runtime {
    // A release callback may synchronously close the dataset. The coordinator
    // holds the worker gate until every child returns, so defer that close too.
    pub(super) fn on_pass_thread(&self) -> bool {
        std::ptr::eq(ACTIVE.get(), self)
    }

    pub(super) fn inside_pass() -> bool {
        !ACTIVE.get().is_null()
    }

    pub(super) fn after_pass(close: impl FnOnce() + Send + 'static) {
        if let Some(pending) = PENDING.try_with(Local::take).ok().flatten() {
            pending.lock().push(Box::new(close));
            PENDING.set(Some(pending));
        } else {
            Operation::after(close);
        }
    }

    fn in_pass<T>(&self, cleanup: &Cleanup, run: impl FnOnce() -> T) -> T {
        struct Restore(*const Runtime, Option<Pending>);
        impl Drop for Restore {
            fn drop(&mut self) {
                ACTIVE.set(self.0);
                PENDING.set(self.1.take());
            }
        }
        let _restore = Restore(
            ACTIVE.replace(self),
            PENDING.replace(Some(cleanup.0.clone())),
        );
        let _operation = Operation::enter();
        run()
    }
}

#[test]
fn shared_single_worker_releases_another_dataset_after_dispatch() {
    use std::sync::mpsc;
    for direct in [false, true] {
        let pool = ViewPool::new(NonZeroUsize::MIN);
        let open = || {
            let s = Arc::new(Store::in_memory(Default::default()));
            let rt = Runtime::open(
                None,
                s.dataset_id(),
                RuntimeOptions {
                    pass_pool: pool.clone(),
                    ..Default::default()
                },
            );
            rt.set_host(Arc::new(OpenHost));
            rt.put(&s, "v", ViewDef::table("SELECT ?s WHERE { ?s ?p ?o }"))
                .unwrap();
            (rt, s)
        };
        let (a, sa) = open();
        let (b, sb) = open();
        let (entered, started) = mpsc::channel();
        let (gate, waiting) = mpsc::channel();
        let (done, closed) = mpsc::channel();
        let timeout = Duration::from_secs(10);
        let waiting = Mutex::new(waiting);
        let other = b.clone();
        let store = sb.clone();
        *a.note_pass_hook.lock() = Some(Arc::new(move |_| {
            entered.send(()).unwrap();
            waiting.lock().recv_timeout(timeout).unwrap();
            assert!(other.worker_busy());
            let (b, store, done) = (other.clone(), store.clone(), done.clone());
            if direct {
                other.close(&store);
                done.send(()).unwrap();
                return;
            }
            other.defer_close(move || {
                assert!(rayon::current_thread_index().is_none());
                b.close(&store);
                done.send(()).unwrap();
            });
        }));
        let owned = sa.clone();
        let first = a
            .spawn_worker("views-a".into(), sa.subscribe_commits(), move || {
                Some(sa.clone())
            })
            .unwrap();
        started.recv_timeout(timeout).unwrap();
        let second = b
            .spawn_worker("views-b".into(), sb.subscribe_commits(), move || {
                let _ = gate.send(());
                Some(sb.clone())
            })
            .unwrap();
        closed.recv_timeout(timeout).unwrap();
        *a.note_pass_hook.lock() = None;
        a.close(&owned);

        first.join().unwrap();
        second.join().unwrap();
        assert!(b.is_closed());
    }
}
