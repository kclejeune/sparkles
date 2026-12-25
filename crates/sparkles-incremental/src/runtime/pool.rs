//! The lazy default pool is shared across datasets. A server with a specific
//! thread count passes the same handle to each runtime through RuntimeOptions.
use super::*;
use std::{cell::Cell as Local, num::NonZeroUsize, sync::OnceLock};

#[derive(Clone, Debug)]
pub struct ViewPool {
    threads: NonZeroUsize,
    pool: Arc<OnceLock<Option<rayon::ThreadPool>>>,
    dispatch: Arc<Mutex<()>>,
    /// rounds running on their dataset's own thread because another dataset has the pool
    inline: Arc<AtomicUsize>,
}

/// How long a round waits for the workers before it looks again for a place beside them.
const INLINE_WAIT: Duration = Duration::from_millis(5);

/// One of the `threads` rounds that may run beside the pool.
struct Inline<'a>(&'a AtomicUsize);

impl<'a> Inline<'a> {
    fn enter(running: &'a AtomicUsize, most: usize) -> Option<Self> {
        running
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < most).then_some(n + 1)
            })
            .ok()
            .map(|_| Self(running))
    }
}

impl Drop for Inline<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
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
            inline: Arc::default(),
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
    // execute another cell, even from a different dataset sharing the pool,
    // so one round at a time has the workers. A round that finds them taken
    // runs its cells on its own thread, which steals nothing, and moves to
    // the workers when they come free. A long pass of one dataset therefore
    // holds up no other. As many rounds as the pool has threads may do so
    // at once, and any further one waits for one of them or for the workers.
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
        // Run the next cell nobody has taken, if there is one.
        let step = || {
            let i = next.fetch_add(1, Ordering::Relaxed);
            let Some(cell) = cells.get(i) else {
                return false;
            };
            let value = runtime.in_pass(&cleanup, || run(cell));
            let _ = results[i].set(value);
            true
        };
        let mut inline = None;
        while next.load(Ordering::Relaxed) < cells.len() {
            let mut workers = self.dispatch.try_lock();
            if workers.is_none() && inline.is_none() {
                inline = Inline::enter(&self.inline, self.threads.get());
                if inline.is_none() {
                    workers = self.dispatch.try_lock_for(INLINE_WAIT);
                    if workers.is_none() {
                        continue;
                    }
                }
            }
            if workers.is_none() {
                step();
                continue;
            }
            drop(inline.take());
            // Every worker must enter its broadcast job before any inner
            // work is available to steal.
            let start = std::sync::Barrier::new(pool.current_num_threads());
            pool.broadcast(|_| {
                start.wait();
                while step() {}
            });
        }
        drop(inline);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const TIMEOUT: Duration = Duration::from_secs(10);

    fn open(pool: &ViewPool) -> (Arc<Runtime>, Arc<Store>) {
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
    }

    /// Hold the first pass of `rt`: the receiver hears that it started, and it goes on
    /// once the sender is used or dropped.
    fn hold(rt: &Runtime) -> (mpsc::Receiver<()>, mpsc::Sender<()>) {
        let (entered, started) = mpsc::channel();
        let (resume, held) = mpsc::channel();
        let held = Mutex::new(Some(held));
        *rt.note_pass_hook.lock() = Some(Arc::new(move |_| {
            let first = held.lock().take();
            if let Some(held) = first {
                entered.send(()).unwrap();
                let _ = held.recv_timeout(TIMEOUT);
            }
        }));
        (started, resume)
    }

    fn work(rt: &Arc<Runtime>, s: &Arc<Store>) -> std::thread::JoinHandle<()> {
        let store = s.clone();
        rt.spawn_worker("views".into(), s.subscribe_commits(), move || {
            Some(store.clone())
        })
        .unwrap()
    }

    fn built(rt: &Runtime) -> bool {
        rt.wait_built("v", TIMEOUT).unwrap().state != ViewState::Building
    }

    /// A pass that closes another dataset in the middle of that dataset's own round
    /// neither waits for the round nor cuts it short.
    #[test]
    fn a_pass_closes_a_dataset_whose_round_runs_beside_the_pool() {
        for direct in [false, true] {
            let pool = ViewPool::new(NonZeroUsize::MIN);
            let (a, sa) = open(&pool);
            let (b, sb) = open(&pool);
            let (entered, started) = mpsc::channel();
            let (done, closed) = mpsc::channel();
            let (b_started, b_resume) = hold(&b);
            let waiting = Mutex::new(Some((b_started, b_resume)));
            let other = b.clone();
            let store = sb.clone();
            *a.note_pass_hook.lock() = Some(Arc::new(move |_| {
                let Some((b_started, b_resume)) = waiting.lock().take() else {
                    return;
                };
                entered.send(()).unwrap();
                // B's pass runs while this one has the only worker.
                b_started.recv_timeout(TIMEOUT).unwrap();
                assert!(other.worker_busy());
                let (b, store, done) = (other.clone(), store.clone(), done.clone());
                if direct {
                    other.close(&store);
                    done.send(()).unwrap();
                } else {
                    other.defer_close(move || {
                        assert!(rayon::current_thread_index().is_none());
                        b.close(&store);
                        done.send(()).unwrap();
                    });
                }
                b_resume.send(()).unwrap();
            }));
            let first = work(&a, &sa);
            started.recv_timeout(TIMEOUT).unwrap();
            let second = work(&b, &sb);
            closed.recv_timeout(TIMEOUT).unwrap();
            a.close(&sa);

            first.join().unwrap();
            second.join().unwrap();
            assert!(b.is_closed());
        }
    }

    /// While one dataset's pass has the workers, the other datasets finish their rounds
    /// on their own threads, no more at once than the pool has threads.
    #[test]
    fn a_long_pass_does_not_hold_up_other_datasets() {
        let pool = ViewPool::new(NonZeroUsize::MIN);
        let datasets: Vec<_> = (0..3).map(|_| open(&pool)).collect();
        let holds: Vec<_> = datasets.iter().map(|(rt, _)| hold(rt)).collect();
        let mut workers = Vec::new();
        for i in 0..2 {
            workers.push(work(&datasets[i].0, &datasets[i].1));
            holds[i].0.recv_timeout(TIMEOUT).unwrap();
        }
        // one round has the pool and one runs beside it, which is all that may run
        workers.push(work(&datasets[2].0, &datasets[2].1));
        assert!(holds[2].0.recv_timeout(Duration::from_millis(100)).is_err());
        // both others finish in turn while the first pass still has the pool
        holds[1].1.send(()).unwrap();
        assert!(built(&datasets[1].0));
        holds[2].0.recv_timeout(TIMEOUT).unwrap();
        holds[2].1.send(()).unwrap();
        assert!(built(&datasets[2].0));
        assert!(datasets[0].0.worker_busy());
        assert!(pool.dispatch.is_locked());
        holds[0].1.send(()).unwrap();
        assert!(built(&datasets[0].0));
        for (rt, s) in &datasets {
            rt.close(s);
        }
        for worker in workers {
            worker.join().unwrap();
        }
        assert_eq!(pool.inline.load(Ordering::Acquire), 0);
    }
}
